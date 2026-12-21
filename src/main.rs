#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use anyhow::{Context, Result};
use costa_livre_launcher::{
    gamepad::{GamepadInput, PadAction, PadStatus},
    compat, game_process, hd_pack, invites, reports, saves, launcher_health, storage_tools,
    launcher_reliability::{self as reliability, MaintenanceOperation as Operation, MaintenanceOutcome as Outcome},
};
use costa_livre_launcher::{
    install::{self, Installed},
    release::{self, Candidate, Platform, ReleaseAvailability, ReleaseHint},
};
use serde::{Deserialize, Serialize};
use slint::winit_030::WinitWindowAccessor;
use slint::{CloseRequestResponse, ComponentHandle, Timer, TimerMode};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::{Path, PathBuf},
    process::{Child, Command},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU8, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime},
};

mod initial_folder;
mod lab;
mod low_profile;
mod game_quality;
mod launcher_sound;
mod launcher_distribution;
mod startup_updates;
#[cfg(test)]
mod desktop_journey_tests;
use launcher_distribution as distribution;

slint::include_modules!();

#[derive(Clone, Default, Deserialize, Serialize)]
struct Preferences {
    beta: bool,
    auto: bool,
    // A manual pause survives refresh/restart, without changing auto-update
    // policy for any other package or persisting the release URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    paused_download: Option<String>,
    #[serde(default)]
    invite_notifications: bool,
    #[serde(default)]
    city: u8,
    #[serde(default)]
    game_quality: i32,
    #[serde(default)]
    low_profile: bool,
    #[serde(default)]
    reduce_motion: bool,
    #[serde(default)]
    background_downloads: bool,
    #[serde(default)]
    download_rate: u64,
    #[serde(default)]
    offline: bool,
    #[serde(default)]
    appearance: Appearance,
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
struct Appearance {
    cover: i32,
    accent: i32,
    contrast: bool,
    opacity: i32,
    startup_sound: bool,
    action_sounds: bool,
    night_silence: bool,
    sound_volume: u8,
    light_launcher: bool,
    pins: [i32; 3],
}
impl Default for Appearance {
    fn default() -> Self {
        Self {
            cover: 0, accent: 0, contrast: false, opacity: 100, startup_sound: false,
            action_sounds: true, night_silence: false, sound_volume: 35, light_launcher: false, pins: [-1; 3],
        }
    }
}
fn pins(values: [i32; 3]) -> [i32; 3] {
    let mut clean = [-1; 3];
    let mut n = 0;
    for value in values {
        if (0..=6).contains(&value) && !clean[..n].contains(&value) {
            clean[n] = value;
            n += 1;
        }
    }
    clean
}
fn set_appearance(ui: &Launcher, v: &Appearance) {
    ui.set_cover_choice(v.cover.clamp(0, 3));
    ui.set_theme_accent(v.accent.clamp(0, 3));
    ui.set_theme_contrast(v.contrast);
    ui.set_theme_opacity(v.opacity.clamp(80, 100));
    ui.set_startup_sound(v.startup_sound);
    ui.set_action_sounds(v.action_sounds);
    ui.set_night_silence(v.night_silence);
    ui.set_sound_volume(i32::from(v.sound_volume.min(100)));
    ui.set_launcher_light(v.light_launcher);
    let [a,b,c] = pins(v.pins);
    ui.set_nav_pin_1(a);
    ui.set_nav_pin_2(b);
    ui.set_nav_pin_3(c);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Busy {
    Idle,
    Checking,
    Downloading,
    Restoring,
}

const TRANSFER_OPEN: u8 = 0;
const TRANSFER_CANCELLED: u8 = 1;
const TRANSFER_COMMITTING: u8 = 2;
const TRANSFER_PAUSED: u8 = 3;

/// Cancellation and the commit worker contend on one atomic boundary.
fn claim_transfer(phase: &AtomicU8, next: u8) -> bool {
    phase.compare_exchange(TRANSFER_OPEN, next, Ordering::AcqRel, Ordering::Acquire).is_ok()
}

fn complete_intact_repair(phase: &AtomicU8, version: Installed) -> Result<Installed> {
    anyhow::ensure!(claim_transfer(phase, TRANSFER_COMMITTING), "reparo cancelado antes da conclusão");
    Ok(version)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum ReportDiscard { Recreate, Close }

struct Model {
    folder: PathBuf,
    desktop_action: Option<distribution::DesktopAction>,
    desktop_status: String,
    desktop_working: bool,
    pc_check_job: Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>,
    pc_check_summary: String,
    pc_check_title: String,
    pc_check_advice: String,
    pc_check_video_block: String,
    pc_check_video: String,
    pc_check_ready: bool,
    pc_check_revision: u64,
    pc_export_busy: bool,
    pc_export_status: String,
    quality_preview_pending: bool,
    anchor: PathBuf,
    _anchor_lock: Arc<install::LauncherLock>,
    maintenance_status: String,
    exported_fingerprint: String,
    maintenance_history: String,
    maintenance_cancellable: bool,
    history_tasks: mpsc::Sender<(PathBuf, Operation, Outcome, Option<String>)>,
    recovery_pending: bool,
    save_observation: Option<saves::Observation>,
    launch_reference: Option<(PathBuf, SystemTime)>,
    launch_generation: u64,
    launch_diagnostic: Option<String>,
    pending_exit: Option<(std::process::ExitStatus, bool)>,
    active_transfer: Option<(Operation, String)>,
    transfer_key: Option<String>,
    republished_asset: Option<(u64, String)>,
    allow_older_once: Option<(String, Instant)>,
    platform: Platform,
    active: Option<Installed>,
    integrity_blocked: bool,
    disk_snapshot: Option<DisplayDisk>,
    disk_probe_pending: bool,
    disk_probe_after: Instant,
    process_probe_revision: u64,
    process_verifying: bool,
    compat_exit_first_idle: bool,
    process_probe_notice: Option<String>,
    remote: Option<Candidate>,
    radar: Option<release::PatchRadar>,
    prepared: Option<install::PreparedInstall>,
    recovery: Option<String>,
    missing_runtime: Option<compat::MissingRuntime>,
    launcher_update: Option<distribution::Prepared>,
    launcher_available: Option<distribution::Update>,
    launcher_update_busy: bool,
    launcher_update_supported: bool,
    launcher_update_message: String,
    startup_updates: startup_updates::StartupUpdates,
    apply_launcher_on_exit: bool,
    busy: Busy,
    close_pending: bool,
    launch_pending: bool,
    report_baseline: String,
    report_discard_until: Option<(ReportDiscard, String, Instant)>,
    message: String,
    toast: Option<(String, bool, Instant)>,
    install_offer: Option<(u64, String, PathBuf)>,
    install_offer_space: Option<install::InstallSpace>,
    initial_path: Option<(PathBuf, u64)>,
    picker_epoch: u64,
    picker_busy: bool,
    picker_notice: String,
    install_checked_intact: bool,
    progress: f32,
    child: Option<Child>,
    measurement: Option<costa_livre_launcher::studio::Session>,
    launched_at: Option<Instant>,
    startup_noted: bool,
    shortcut_after_install: bool,
    available_beta: bool,
    cancel: Arc<AtomicBool>,
    transfer_phase: Arc<AtomicU8>,
    launcher_lock: Arc<install::LauncherLock>,
    prefs: Preferences,
    next_check: Instant,
    release_failures: u32,
    catalog_request_invalidated: bool,
    last_catalog: Option<Instant>,
    rate_limited_until: Option<Instant>,
    cooldown_seconds: u64,
    next_activation_probe: Instant,
    profile_error: Option<String>,
    next_progress_paint: Instant,
    release_diagnostic: Option<ReleaseDiagnostic>,
    hd_pack_working: bool,
    hd_pack_status: String,
    device_download_busy: bool,
    device_download_generation: u64,
    device_download_status: String,
    blocked_newer: Option<String>,
    auto_declined: Option<u64>,
    install_retry_at: Instant,
    install_retry_count: u8,
    install_retry_asset: Option<u64>,
    rollback_until: Option<(u64, Instant)>,
    pending_room_link: Option<costa_livre_launcher::invite_link::Pending>,
    room_link_notice: String,
    room_link_revision: u64,
    room_link_support: Option<(PathBuf, bool)>,
    social_channel: Option<Arc<costa_livre_launcher::social::Channel>>,
    friends_loading: bool,
    friends_helper: bool,
    friends_cancel: Option<Arc<AtomicBool>>,
    friends_stale: bool,
    friends_live_until: Option<Instant>,
    game_external: bool,
    friends_status: String,
    friends: Option<costa_livre_launcher::social::Snapshot>,
    friends_epoch: u64,
    friends_revision: u64,
    painted_friends_revision: std::cell::Cell<Option<u64>>,
    next_friends_refresh: Instant,
    invite_tracker: invites::InviteTracker,
    report_stage: reports::Stage,
    invite_test_pending: bool,
    invite_test_status: String,
    report_browser_message: Option<String>,
}

struct RoomLinkScan {
    revision: u64,
    invite: Option<costa_livre_launcher::invite_link::Pending>,
    support: Option<(PathBuf, bool)>,
}

type RoomLinkBuild = Option<(String, PathBuf)>;

fn scan_room_link(anchor: &Path, revision: u64, build: RoomLinkBuild) -> RoomLinkScan {
    use costa_livre_launcher::invite_link as link;
    let invite = link::load(anchor);
    let support = build.filter(|(tag, _)| invite.as_ref().is_some_and(|p| &p.tag == tag))
        .map(|(_, exe)| {
            let supported = link::game_supports(&exe);
            (exe, supported)
        });
    RoomLinkScan { revision, invite, support }
}

#[derive(PartialEq, Eq)]
struct QualityPreviewContext {
    folder: PathBuf,
    active: Option<(u64, String, PathBuf)>,
    pc_revision: u64,
}

#[derive(PartialEq, Eq)]
struct DisplayDisk {
    active: Option<(u64, String, PathBuf)>,
    valid: bool,
    runner: Option<&'static str>,
    missing_runtime: Option<compat::MissingRuntime>,
    alternate: Option<compat::Runner>,
    has_previous: bool,
}

fn active_identity(active: Option<&Installed>) -> Option<(u64, String, PathBuf)> {
    active.map(|v| (v.asset_id, v.directory.clone(), v.executable.clone()))
}

fn probe_game_profile(folder: &Path) -> Result<bool> {
    Ok(game_process::profile::probe(folder)? || game_process::running(folder)?)
}

/// The selector has already been committed. Never tell the player that
/// nothing changed if verification of the newly selected files failed.
#[derive(Debug)]
struct ReviewPending(Installed);

impl std::fmt::Display for ReviewPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("A versão foi aplicada, mas a verificação final não terminou. Rode Verificar prontidão ou volte à versão anterior.")
    }
}

fn review_committed(folder: &Path, version: Installed, check: impl Fn() -> Result<()>) -> Result<Installed> {
    let verify = || -> Result<()> {
        check()?;
        if game_process::integrity::blocked(folder, &version)? {
            game_process::integrity::verify_and_clear_checked(folder, &version, &check)?;
        }
        Ok(())
    };
    match verify() {
        Ok(()) => Ok(version),
        Err(error) => Err(error.context(ReviewPending(version))),
    }
}

enum Notification {
    DesktopDone(Result<&'static str>),
    PcInventoryDone(u64, costa_livre_launcher::pc_check::Inventory),
    PcVideoDone(u64, String),
    PcReportExported(Result<PathBuf>),
    QualityPreviews(QualityPreviewContext, Option<game_quality::Previews>),
    DiskProbe(PathBuf, u64, DisplayDisk, Option<Result<bool>>),
    InstallSpace((u64, String, PathBuf), install::InstallSpace),
    FolderPreview(u64, Result<Option<(PathBuf, u64)>>),
    FolderChosen(Result<(PathBuf, Arc<install::LauncherLock>)>, bool),
    RepairIntact(Installed),
    ActivationDeferred(install::PreparedInstall),
    RuntimeSwitched(compat::Runner, bool, Result<()>),
    Checked { beta: bool, result: Result<ReleaseAvailability> },
    Progress(f32, String),
    Launched(Result<((Child, costa_livre_launcher::studio::Session), Option<saves::Observation>, Option<Arc<costa_livre_launcher::social::Channel>>)>),
    SocialAction(u64, Result<&'static str>),
    Interrupted(Result<Option<reliability::InterruptedTransfer>>),
    HistoryDone(PathBuf, String),
    MaintenanceCommitting,
    MaintProgress(String),
    MaintDone(Operation, Result<String>),
    Exported(Result<(PathBuf, String)>),
    Moved(Result<(PathBuf, Arc<install::LauncherLock>)>),
    Readiness(launcher_health::Readiness, Result<Option<String>>, Result<()>),
    ExitDiagnosis(u64, PathBuf, launcher_health::ExitReview),
    PlayerLogOpened(u64, Result<()>),
    ObservationDone(PathBuf, Result<()>),
    Prepared(Result<install::PreparedInstall>),
    Activated(Result<Installed>),
    InstallCommitting,
    InviteTest(Result<()>),
    RollbackReady(Result<(Installed, Option<saves::Backup>, game_process::profile::Lease)>),
    Restored(Result<(Installed, Option<saves::Backup>)>),
    Friends(u64, Result<costa_livre_launcher::social::Snapshot>),
    BrowserOpened { report: bool, result: Result<()> },
    HdPackDone(Result<()>),
    DeviceDownloadResolved(u64, release::OtherDevice, Result<release::DeviceDownload>),
    DeviceDownloadOpened(u64, release::OtherDevice, release::DeviceDownload, Result<()>),
    DeviceCatalogOpened(u64, Result<()>),
    LauncherUpdate(Result<distribution::Prepared>),
    LauncherCatalog { startup: bool, result: Result<Option<distribution::Update>> },
    OpenInstall(Result<()>),
    ShortcutCreated(Result<()>),
    Uninstalled(Result<Option<PathBuf>>),
}

enum ReleaseDiagnostic {
    NoPublishedRelease,
    BetaDisabled(ReleaseHint, bool),
    NoCompatiblePackage(ReleaseHint),
    CheckFailed(String),
}

impl ReleaseDiagnostic {
    fn label(&self) -> &'static str {
        match self {
            Self::NoPublishedRelease => "Sem versão publicada",
            Self::BetaDisabled(..) => "Beta desativada",
            Self::NoCompatiblePackage(_) => "Sem pacote compatível",
            Self::CheckFailed(_) => "Consulta indisponível",
        }
    }

    fn detail(&self, platform: Platform) -> String {
        match self {
            Self::NoPublishedRelease => {
                "Ainda não há versão publicada. Rascunhos não aparecem no launcher.".into()
            }
            Self::BetaDisabled(info, true) => format!(
                "Beta {} encontrada para {}. Ative “Receber versões beta do jogo” em Opções → Versões.",
                info.tag,
                platform.name()
            ),
            Self::BetaDisabled(info, false) => format!(
                "Beta {} encontrada, mas não há pacote {} reconhecido. As betas estão desativadas em Opções → Versões.",
                info.tag,
                platform.name()
            ),
            Self::NoCompatiblePackage(info) => format!(
                "{} {} encontrada, mas nenhum pacote {} foi reconhecido.",
                if info.prerelease { "Beta" } else { "Versão" },
                info.tag,
                platform.name()
            ),
            Self::CheckFailed(error) => format!("Não consegui verificar as releases: {error}"),
        }
    }

    fn release_url(&self) -> Option<&str> {
        match self {
            Self::BetaDisabled(info, _) | Self::NoCompatiblePackage(info) => {
                Some(info.url.as_str())
            }
            _ => None,
        }
    }
}

fn accept_report_discard(
    pending: &mut Option<(ReportDiscard, String, Instant)>,
    baseline: &str,
    draft: &str,
    action: ReportDiscard,
    now: Instant,
) -> bool {
    if draft == baseline || pending.take().is_some_and(|(was, text, until)|
        was == action && text == draft && now < until)
    {
        *pending = None;
        return true;
    }
    *pending = Some((action, draft.to_owned(), now + Duration::from_secs(20)));
    false
}

#[derive(Debug)]
struct OlderSave(String);
impl std::fmt::Display for OlderSave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { f.write_str(&self.0) }
}
impl std::error::Error for OlderSave {}

fn selected_library(anchor: &Path) -> Result<PathBuf> {
    storage_tools::library::selected(anchor)
}
// Keep the existing pointer in place when a removable library is missing.
fn select_library_with_recovery(anchor: &Path) -> Result<Option<PathBuf>> {
    let err = match selected_library(anchor) {
        Ok(path) => return Ok(Some(path)),
        Err(err) => err,
    };
    let ui = LibraryRecovery::new().context("abrir recuperação da biblioteca")?;
    ui.set_detail(format!("{err:#}").into());
    let close = ui.as_weak();
    ui.on_close_recovery(move || { if let Some(ui) = close.upgrade() { let _ = ui.hide(); } });
    let current = Rc::new(RefCell::new(None));
    let result = Rc::clone(&current);
    let origin = anchor.to_owned();
    let weak = ui.as_weak();
    ui.on_retry(move || {
        let Some(ui) = weak.upgrade() else { return; };
        match selected_library(&origin) {
            Ok(path) => { *current.borrow_mut() = Some(path); let _ = ui.hide(); }
            Err(err) => ui.set_detail(format!("{err:#}").into()),
        }
    });
    ui.run()?;
    let selected = result.borrow_mut().take();
    Ok(selected)
}

fn save_library(anchor: &Path, location: &Path) -> Result<()> {
    storage_tools::library::remember(anchor, location)
}
fn remaining_wait(limit: Option<Instant>, now: Instant) -> u64 {
    let left = limit.map_or(Duration::ZERO, |until| until.saturating_duration_since(now));
    left.as_secs().saturating_add(u64::from(left.subsec_nanos() > 0))
}

fn rollback_hint(previous: Option<bool>, ready: bool) -> &'static str {
    match (previous, ready) {
        (Some(true), true) => "Os saves transacionais conhecidos são copiados antes da troca. Preferências legadas do sistema e dados em nuvem ficam de fora.",
        (Some(true), false) => "Há uma versão anterior. Para restaurar, feche o jogo e aguarde o fim da operação atual.",
        (Some(false), _) => "Nenhuma versão anterior foi encontrada nesta biblioteca.",
        (None, _) => "Verificando se há uma versão anterior…",
    }
}

#[cfg(test)]
#[test]
fn distinguish_busy_rollback_and_cooldown_from_absence() {
    let now = Instant::now();
    assert_eq!(remaining_wait(None, now), 0);
    assert_eq!(remaining_wait(Some(now), now), 0);
    assert_eq!(remaining_wait(Some(now + Duration::from_millis(1001)), now), 2);
    assert!(rollback_hint(Some(true), false).starts_with("Há uma"));
    assert!(rollback_hint(Some(false), false).starts_with("Nenhuma"));
    assert!(rollback_hint(None, false).starts_with("Verificando"));
}

fn utc_day(seconds: u64) -> String {
    // Convert Unix days to a Gregorian calendar date.
    let z = (seconds / 86400).min(2_932_896) as i64 + 719468;
    let era = z / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{day:02}/{month:02}/{year} {:02}:{:02} UTC", seconds / 3600 % 24, seconds / 60 % 60)
}
fn history_text(folder: &Path) -> String {
    match reliability::maintenance_history(folder) {
        Err(_) => "Não consegui ler o histórico local.".into(),
        Ok(entries) if entries.is_empty() => "Nenhuma manutenção registrada.".into(),
        Ok(entries) => entries.into_iter().take(12).map(|e| {
            let op = match e.operation {
                Operation::Install => "Instalação", Operation::Update => "Atualização",
                Operation::Repair => "Reparo", Operation::Rollback => "Restauração",
                Operation::Verify => "Verificação", Operation::Recovery => "Recuperação",
                Operation::Backup => "Backup", Operation::Move => "Mudança de pasta",
                Operation::Import => "Importação", Operation::Export => "Exportação",
                Operation::Republished => "Release republicada",
                Operation::Uninstall => "Desinstalação",
            };
            let state = match e.outcome {
                Outcome::Succeeded => "concluído", Outcome::Failed => "falhou",
                Outcome::Cancelled => "cancelado", Outcome::Interrupted => "interrompido",
                Outcome::Detected => "detectado",
            };
            format!("{} · {op}: {state}{}", utc_day(e.timestamp),
                e.tag.map_or(String::new(), |tag| format!(" · {tag}")))
        }).collect::<Vec<_>>().join("\n"),
    }
}

impl Model {
    fn can_maintain(&self) -> bool {
        self.busy == Busy::Idle && !self.recovery_pending && !self.close_pending
            && !self.launch_pending && !self.game_running() && !self.friends_loading
            && self.profile_error.is_none()
    }

    fn log_maintenance(&mut self, operation: Operation, outcome: Outcome, tag: Option<&str>) {
        let _ = self.history_tasks.send((self.folder.clone(), operation, outcome, tag.map(str::to_owned)));
    }

    fn cancel_maintenance(&mut self) {
        if self.maintenance_cancellable && claim_transfer(&self.transfer_phase, TRANSFER_CANCELLED) {
            self.cancel.store(true, Ordering::Release);
            self.maintenance_status = "Cancelando sem alterar a biblioteca…".into();
        }
    }

    fn maintain(&mut self, action: &str, destination: &str, fingerprint: &str, tx: mpsc::Sender<Notification>) {
        if action == "cancel" {
            self.cancel_maintenance();
            return;
        }
        if !self.can_maintain() {
            self.maintenance_status = "Aguarde a tarefa atual ou feche o jogo primeiro.".into();
            return;
        }
        let destination = PathBuf::from(destination.trim());
        if matches!(action, "import" | "export" | "move") && !destination.is_absolute() {
            self.maintenance_status = "Informe um caminho absoluto, não um caminho relativo.".into();
            return;
        }
        let folder = self.folder.clone();
        let version = self.active.clone();
        let lock = self.launcher_lock.clone();
        self.cancel.store(false, Ordering::Release);
        let cancel = self.cancel.clone();
        match action {
            "verify" => {
                self.busy = Busy::Restoring;
                self.maintenance_status = "Verificando arquivos e versão dos saves…".into();
                std::thread::spawn(move || {
                    let _lock = lock;
                    let full = (|| -> Result<()> {
                        let _lease = game_process::profile::lease_all_library(&folder)?;
                        let version = version.as_ref().context("nenhuma instalação para verificar")?;
                        game_process::integrity::verify_and_clear_checked(&folder, version, || _lease.check())
                    })();
                    let readiness = launcher_health::check(&folder, version.as_ref());
                    let warning = version.as_ref().map_or(Ok(None), |v| saves::version_warning(&folder, v));
                    let _ = tx.send(Notification::Readiness(readiness, warning, full));
                });
            }
            "wine" | "proton" => {
                if !version.as_ref().is_some_and(|v| compat::uses_compat(&v.executable)) { return; }
                let runner = if action == "wine" { compat::Runner::Wine } else { compat::Runner::Proton };
                self.switch_runtime(runner, false, tx);
            }
            "backup" => {
                self.busy = Busy::Restoring;
                self.maintenance_status = "Copiando e verificando os saves locais conhecidos…".into();
                std::thread::spawn(move || {
                    let _lock = lock;
                    let result = (|| -> Result<String> {
                        let _lease = game_process::profile::lease_all_library(&folder)?;
                        anyhow::ensure!(!game_process::running(&folder)?, "feche o jogo antes de fazer backup");
                        let backup = saves::backup_all_checked(&folder, || _lease.check())?
                            .context("nenhum progresso local reconhecido para copiar")?;
                        Ok(format!("Backup verificado: {}.{}", backup.path.display(), backup.warning()))
                    })();
                    let _ = tx.send(Notification::MaintDone(Operation::Backup, result));
                });
            }
            "export" => {
                if self.prefs.offline { self.maintenance_status = "Volte online para adquirir o pacote oficial.".into(); return; }
                let Some(candidate) = self.remote.clone() else {
                    self.maintenance_status = "Consulte as releases online e selecione um pacote antes de exportar.".into();
                    return;
                };
                self.busy = Busy::Restoring;
                self.maintenance_status = "Exportando pacote oficial sem incluir seus dados…".into();
                self.maintenance_cancellable = true;
                self.transfer_phase.store(TRANSFER_OPEN, Ordering::Release);
                let phase = self.transfer_phase.clone();
                std::thread::spawn(move || {
                    let _lock = lock;
                    let result = storage_tools::export_bundle_with_gate(&candidate, &destination, &cancel, |_, message| {
                        let _ = tx.send(Notification::MaintProgress(message));
                    }, || {
                        if !claim_transfer(&phase, TRANSFER_COMMITTING) { return false; }
                        let _ = tx.send(Notification::MaintenanceCommitting);
                        true
                    }).map(|fingerprint| (destination, fingerprint));
                    let _ = tx.send(Notification::Exported(result));
                });
            }
            "import" => {
                self.busy = Busy::Downloading;
                self.active_transfer = Some((Operation::Import, String::new()));
                self.transfer_phase.store(TRANSFER_OPEN, Ordering::Release);
                self.progress = 0.0;
                self.message = "Verificando pacote de transferência…".into();
                self.maintenance_status = self.message.clone();
                let allow_network = !self.prefs.offline;
                let proof = fingerprint.trim().to_owned();
                std::thread::spawn(move || {
                    let _lock = lock;
                    let notify = |p, message: String| {
                        let _ = tx.send(Notification::Progress(p, message.clone()));
                        let _ = tx.send(Notification::MaintProgress(message));
                    };
                    let result = reliability::begin_unverified_import(&folder).and_then(|()| {
                        if proof.is_empty() {
                            storage_tools::prepare_import_with_policy(&folder, &destination, allow_network, &cancel, notify)
                        } else {
                            storage_tools::prepare_import_with_fingerprint(&folder, &destination, &proof, &cancel, notify)
                        }
                    });
                    let result = result.and_then(|staged| {
                        let (tag, id) = staged.identity();
                        reliability::begin_verified_transfer(&folder, tag, id, Operation::Import)?;
                        Ok(staged)
                    });
                    let _ = tx.send(Notification::Prepared(result));
                });
            }
            "move" => {
                self.busy = Busy::Restoring;
                self.maintenance_status = "Copiando para o novo local; a origem será preservada.".into();
                self.maintenance_cancellable = true;
                self.transfer_phase.store(TRANSFER_OPEN, Ordering::Release);
                let phase = self.transfer_phase.clone();
                let anchor = self.anchor.clone();
                std::thread::spawn(move || {
                    let result = storage_tools::move_install_with_gate(&folder, &destination, &lock, &cancel, |_, message| {
                        let _ = tx.send(Notification::MaintProgress(message));
                    }, |path| {
                        let new_lock = Arc::new(install::lock(&path)?);
                        save_library(&anchor, &path)?;
                        Ok((path, new_lock))
                    }, || {
                        if !claim_transfer(&phase, TRANSFER_COMMITTING) { return false; }
                        let _ = tx.send(Notification::MaintenanceCommitting);
                        true
                    });
                    let _ = tx.send(Notification::Moved(result));
                });
            }
            _ => {}
        }
    }

    fn newer(&self) -> bool {
        !self.prefs.offline && self.remote.as_ref().is_some_and(|r| {
            self.active.as_ref().is_none_or(|v| {
                let platform_changes = install::platform_for_executable(&v.executable)
                    .is_some_and(|p| p != r.archive.platform());
                reliability::is_republished(v, r) || (r.asset_id != v.asset_id
                    && !(v.published.is_empty() && v.tag == r.tag && !platform_changes)
                    && (r.published > v.published
                        || (r.published == v.published && (r.asset_id > v.asset_id || platform_changes))))
            })
        })
    }

    // Player.log and launch failures belong to one build and runtime prefix.
    // Ignore old async results as well as removing the stale UI controls.
    fn clear_launch_context(&mut self) {
        self.launch_generation = self.launch_generation.wrapping_add(1);
        self.launch_reference = None;
        self.launch_diagnostic = None;
        self.missing_runtime = None;
        self.allow_older_once = None;
    }

    fn runtime_hint(&self) -> Option<compat::MissingRuntime> {
        self.missing_runtime.or_else(|| self.disk_snapshot.as_ref()
            .filter(|disk| disk.valid && !self.integrity_blocked).and_then(|disk| disk.missing_runtime))
    }

    fn beta_settings_offer(&self) -> bool {
        !self.prefs.offline && !self.prefs.beta && self.active.is_none() && self.remote.is_none()
            && matches!(self.release_diagnostic, Some(ReleaseDiagnostic::BetaDisabled(_, true)))
    }

    fn paused_offer(&self) -> bool {
        self.prefs.paused_download.as_deref().is_some_and(|key| {
            self.remote.as_ref().and_then(|c| install::download_fingerprint(c).ok()).as_deref() == Some(key)
        })
    }

    fn can_pause(&self) -> bool {
        self.busy == Busy::Downloading && self.progress < 0.72 && self.prepared.is_none()
            && self.transfer_key.is_some()
            && matches!(self.active_transfer, Some((Operation::Install | Operation::Update, _)))
    }

    fn switching_to_native_linux(&self) -> bool {
        self.platform == Platform::Linux
            && self.remote.as_ref().is_some_and(|remote| remote.archive.platform() == Platform::Linux)
            && self.active.as_ref().is_some_and(|v| compat::uses_compat(&v.executable))
    }

    fn repairable(&self) -> bool {
        self.active.is_some()
    }

    fn game_running(&self) -> bool {
        self.child.is_some() || self.game_external || self.process_verifying
    }

    fn profile_in_use(&self) -> Result<bool> {
        probe_game_profile(&self.folder)
    }

    fn advance_social_session(&mut self) {
        if !self.game_running() { self.social_channel = None; }
        self.friends_revision = self.friends_revision.wrapping_add(1);
        self.cancel_pending_friends();
        self.friends = None;
        self.friends_live_until = None;
        self.friends_stale = false;
        self.invite_tracker = invites::InviteTracker::default();
        self.friends_status = if self.game_running() {
            "Processo do jogo em execução. Aguarde a sincronização de Amigos.".into()
        } else {
            "Jogo fechado. Clique em Sincronizar para consultar a lista.".into()
        };
        self.next_friends_refresh = Instant::now();
    }

    fn cancel_pending_friends(&mut self) {
        if let Some(cancel) = self.friends_cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.friends_epoch = self.friends_epoch.wrapping_add(1);
        self.friends_loading = false;
        self.friends_helper = false;
    }

    fn active_complete(&self) -> bool {
        !self.integrity_blocked && self.active.as_ref().is_some_and(|v| {
            install::executable_path(&self.folder, v)
                .is_ok_and(|p| install::valid_local_unity_player(&p))
        })
    }

    fn probe_disk(&mut self, tx: &mpsc::Sender<Notification>, minimized: bool) {
        let now = Instant::now();
        if self.disk_probe_pending || now < self.disk_probe_after || self.busy == Busy::Restoring {
            return;
        }
        self.disk_probe_pending = true;
        let steady_game = self.game_running() && (self.startup_noted || self.game_external);
        let quiet = self.busy == Busy::Idle && self.child.is_none() && !self.game_external;
        let low_activity = (minimized && (quiet || steady_game)
            || self.prefs.appearance.light_launcher && steady_game)
            && !self.process_verifying && !self.launch_pending && self.prepared.is_none();
        let detached_compat = self.child.is_none() && self.game_external && !self.process_verifying
            && self.prepared.is_none()
            && self.active.as_ref().is_some_and(|v| compat::uses_compat(&v.executable));
        // An idle established compat wrapper otherwise re-hashes the complete
        // package and launches the Unity helper every two seconds during play.
        self.disk_probe_after = now + Duration::from_secs(if detached_compat { 15 }
            else if low_activity { 8 } else { 2 });
        let folder = self.folder.clone();
        let active = self.active.clone();
        let revision = self.process_probe_revision;
        // Don't mistake the activation worker's own save-profile lease for a game.
        let check_profile = self.busy != Busy::Downloading || self.prepared.is_some()
            || self.child.is_some() || self.process_verifying;
        let confirm_compat = self.child.is_none() && (self.process_verifying || self.game_external)
            && active.as_ref().is_some_and(|v| compat::uses_compat(&v.executable));
        let tx = tx.clone();
        std::thread::spawn(move || {
            let result = check_profile.then(|| {
                let running = probe_game_profile(&folder)?;
                if running || !confirm_compat { return Ok(running); }
                game_process::profile::probe_detached(&folder)
            });
            let disk = DisplayDisk {
                active: active_identity(active.as_ref()),
                valid: active.as_ref().and_then(|v| install::executable_path(&folder, v).ok())
                    .is_some_and(|p| install::valid_local_unity_player(&p)),
                runner: active.as_ref().filter(|v| compat::uses_compat(&v.executable))
                    .and_then(|_| compat::selected_runner(&folder).ok()).map(|r| r.label()),
                missing_runtime: active.as_ref().and_then(|v| compat::missing_runtime(&folder, &v.executable)),
                alternate: active.as_ref().filter(|v| compat::uses_compat(&v.executable))
                    .and_then(|_| compat::available_alternative(&folder)),
                has_previous: install::previous(&folder).is_some(),
            };
            let _ = tx.send(Notification::DiskProbe(folder, revision, disk, result));
        });
    }

    fn refresh_disk_now(&mut self) {
        self.disk_probe_after = Instant::now();
        self.process_probe_revision = self.process_probe_revision.wrapping_add(1);
    }

    fn toast(&mut self, label: impl Into<String>, warning: bool) {
        self.toast = Some((label.into(), warning, Instant::now() + Duration::from_secs(6)));
    }

    fn invalidate_pc_inventory(&mut self) {
        self.pc_check_revision = self.pc_check_revision.wrapping_add(1);
        self.pc_check_ready = false;
        self.pc_check_summary.clear();
        self.pc_check_video_block.clear();
        self.pc_check_video.clear();
        self.pc_check_title = "Verificação desatualizada".into();
        self.pc_check_advice = "A configuração do teste mudou. Verifique este PC novamente.".into();
    }

    fn pc_video_block(&self) -> &str {
        if self.game_running() || self.launch_pending || self.busy == Busy::Downloading || self.busy == Busy::Restoring {
            "Feche o jogo e aguarde a instalação ou manutenção antes do teste de vídeo."
        } else {
            self.pc_check_video_block.as_str()
        }
    }

    fn start_pc_check(&mut self, video: bool, tx: mpsc::Sender<Notification>) {
        if self.pc_check_job.is_some() || self.pc_export_busy || self.close_pending { return; }
        self.pc_export_status.clear();
        if video && (!self.pc_check_ready || !self.pc_video_block().is_empty()) {
            self.pc_check_video = if self.pc_check_ready { self.pc_video_block().into() }
                else { "Verifique este PC antes de testar o vídeo.".into() };
            return;
        }
        if video {
            self.pc_check_video = "Abrindo janela de teste… Pode levar até 60 s.".into();
        } else {
            self.pc_check_ready = false;
            self.pc_check_summary.clear();
            self.pc_check_title = "Verificando este PC…".into();
            self.pc_check_advice = "Lendo equipamento, espaço e suporte gráfico. Não instala nem baixa o jogo.".into();
            self.pc_check_video_block.clear();
            self.pc_check_video.clear();
        }
        let folder = self.folder.clone();
        let package = self.remote.as_ref().map(|offer| offer.size);
        let offline = self.prefs.offline;
        let revision = self.pc_check_revision;
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = Arc::clone(&cancel);
        let worker = std::thread::spawn(move || {
            let result = if video {
                let result = costa_livre_launcher::pc_check::video(&folder, offline, &worker_cancel);
                Notification::PcVideoDone(revision, result)
            } else {
                let result = costa_livre_launcher::pc_check::inventory(&folder, package, offline, &worker_cancel);
                Notification::PcInventoryDone(revision, result)
            };
            let _ = tx.send(result);
        });
        self.pc_check_job = Some((cancel, worker));
    }

    fn quality_preview_context(&self) -> QualityPreviewContext {
        QualityPreviewContext {
            folder: self.folder.clone(),
            active: active_identity(self.active.as_ref()),
            pc_revision: self.pc_check_revision,
        }
    }

    fn request_quality_previews(&mut self, ui: &Launcher, tx: &mpsc::Sender<Notification>) {
        ui.set_quality_previews_available(false);
        ui.set_quality_preview_low(slint::Image::default());
        ui.set_quality_preview_balanced(slint::Image::default());
        ui.set_quality_preview_high(slint::Image::default());
        ui.set_quality_previews_busy(ui.get_quality_compare() && self.active.is_some());
        if !ui.get_quality_compare() || self.quality_preview_pending { return; }
        let Some(exe) = self.active.as_ref().and_then(|v| install::executable_path(&self.folder, v).ok())
            else {
                ui.set_quality_previews_busy(false);
                return;
            };
        let context = self.quality_preview_context();
        let tx = tx.clone();
        self.quality_preview_pending = true;
        if std::thread::Builder::new().name("cl2-quality-previews".into()).spawn(move || {
            let profile = saves::profile_for_game(&context.folder, &exe).ok().flatten();
            let result = game_quality::previews(&exe, profile.as_deref());
            let _ = tx.send(Notification::QualityPreviews(context, result));
        }).is_err() {
            self.quality_preview_pending = false;
            ui.set_quality_previews_busy(false);
        }
    }

    fn paint(&self, ui: &Launcher) {
        ui.set_device_download_busy(self.device_download_busy);
        ui.set_device_download_status(self.device_download_status.as_str().into());
        ui.set_pc_check_busy(self.pc_check_job.is_some() || self.pc_export_busy);
        ui.set_pc_report_ready(self.pc_check_ready && self.pc_check_job.is_none() && !self.pc_export_busy);
        ui.set_pc_export_status(self.pc_export_status.as_str().into());
        ui.set_pc_check_summary(self.pc_check_summary.as_str().into());
        ui.set_pc_check_title(self.pc_check_title.as_str().into());
        ui.set_pc_check_advice(self.pc_check_advice.as_str().into());
        let video_block = self.pc_video_block();
        ui.set_pc_check_video_block(video_block.into());
        ui.set_pc_test_available(self.pc_check_ready && !ui.get_pc_check_busy() && video_block.is_empty());
        ui.set_pc_check_video(self.pc_check_video.as_str().into());

        self.paint_friends(ui);
        ui.set_offline(self.prefs.offline);
        ui.set_maintenance_status(self.maintenance_status.as_str().into());
        ui.set_maintenance_cancel(self.maintenance_cancellable &&
            self.transfer_phase.load(Ordering::Acquire) == TRANSFER_OPEN);
        ui.set_maintenance_fingerprint(self.exported_fingerprint.as_str().into());
        ui.set_maintenance_history(self.maintenance_history.as_str().into());
        ui.set_maintenance_location(format!("Pasta atual: {}", self.folder.display()).into());
        ui.set_maintenance_busy(!self.can_maintain());
        ui.set_offline_toggle_available(matches!(self.busy, Busy::Idle | Busy::Checking) && !self.launcher_update_busy);
        let runtime = self.active.as_ref().is_some_and(|v| compat::uses_compat(&v.executable));
        ui.set_maintenance_linux(runtime);
        ui.set_maintenance_runtime(if runtime {
            self.disk_snapshot.as_ref().and_then(|disk| disk.runner)
                .map(|label| format!("Perfil selecionado: {label}. Cada runtime mantém saves separados."))
                .unwrap_or_else(|| "Escolha um runtime. Os perfis e saves existentes ficam separados.".into()).into()
        } else { "".into() });
        ui.set_invite_test_pending(self.invite_test_pending);
        ui.set_invite_test_status(self.invite_test_status.as_str().into());
        let has_game = !self.integrity_blocked && self.disk_snapshot.as_ref().is_some_and(|disk| disk.valid);
        let downloading = self.busy == Busy::Downloading;
        let hd_installed = ui.get_page() == 3 && self.active.as_ref()
            .and_then(|v| install::executable_path(&self.folder, v).ok())
            .is_some_and(|exe| hd_pack::present(&exe));
        ui.set_hd_pack_game_present(has_game);
        ui.set_hd_pack_available(has_game && !self.prefs.offline && self.can_maintain() && !self.launcher_update_busy);
        ui.set_hd_pack_installed(hd_installed);
        ui.set_hd_pack_status(if self.hd_pack_working { self.message.as_str() }
            else if !hd_installed && self.hd_pack_status.starts_with("Pacote HD instalado") { "" }
            else { self.hd_pack_status.as_str() }.into());
        let phase = self.transfer_phase.load(Ordering::Acquire);
        let committing = downloading && phase == TRANSFER_COMMITTING;
        let running = self.game_running();
        let can_background_update =
            running && has_game && self.busy == Busy::Idle && self.newer() && self.prefs.background_downloads;
        let importing = downloading && matches!(&self.active_transfer, Some((Operation::Import, _)));
        let inspecting = downloading && self.progress == 0.0 &&
            matches!(&self.active_transfer, Some((Operation::Repair, _)));
        ui.set_importing(importing);
        ui.set_inspecting(inspecting);
        let stage = if downloading {
            if committing || self.prepared.is_some() || self.progress >= 0.73 { 3 }
            else if self.progress >= 0.725 { 2 } else { 1 }
        } else { 0 };
        let action = if downloading {
            if self.prepared.is_some() && running { "Feche o jogo" }
            else if committing || stage == 3 { "Instalando…" }
            else if stage == 2 || inspecting {
                "Verificando…"
            } else if importing { "Importando…" } else { "Baixando…" }
        } else if self.desktop_working {
            "Alterando menu…"
        } else if self.busy == Busy::Restoring {
            "Restaurando…"
        } else if self.launch_pending {
            "Abrindo…"
        } else if self.profile_error.is_some() && !downloading {
            "Perfil inacessível"
        } else if self.process_verifying && !downloading {
            "Verificando execução…"
        } else if running && !can_background_update {
            if self.launched_at.is_some() && !self.startup_noted { "Iniciando…" }
            else { "Processo em execução" }
        } else if self.friends_helper {
            "Sincronizando…"
        } else if self.busy == Busy::Checking {
            if has_game { "Jogar" } else { "Consultando…" }
        } else if self.beta_settings_offer() {
            "Opções de beta"
        } else if self.newer() {
            if self.paused_offer() { "Retomar" } else if has_game { "Atualizar" } else { "Instalar" }
        } else if has_game {
            "Jogar"
        } else if self.prefs.offline {
            "Modo offline"
        } else if self.repairable() && self.busy == Busy::Idle {
            "Reparar"
        } else if let Some(diagnostic) = &self.release_diagnostic {
            diagnostic.label()
        } else {
            "Sem pacote"
        };
        ui.set_action_text(action.into());
        ui.set_action_enabled(
            self.busy != Busy::Restoring
                && !self.launch_pending && !self.recovery_pending
                && self.profile_error.is_none()
                && (!running || can_background_update)
                && !downloading
                && !self.friends_helper
                && (has_game || !self.prefs.offline && self.busy == Busy::Idle
                    && (self.remote.is_some() || self.repairable() || self.beta_settings_offer())),
        );
        ui.set_has_game(has_game && !running && !self.friends_helper && !self.launch_pending);
        ui.set_can_play_installed(
            has_game
                && !self.launch_pending && !self.recovery_pending
                && self.profile_error.is_none()
                && self.busy != Busy::Restoring
                && !running
                && !self.friends_helper
                && !committing
                && !self.hd_pack_working
                && (!downloading || self.prefs.background_downloads),
        );
        ui.set_recovery_message(self.recovery.as_deref().unwrap_or_default().into());
        ui.set_launch_diagnostic(self.launch_diagnostic.as_deref().unwrap_or_default().into());
        ui.set_launch_log_available(self.launch_reference.is_some());
        ui.set_launch_alternative(self.alternative_runner().map_or("", |runner| runner.label()).into());
        let runtime_hint = self.runtime_hint();
        ui.set_runtime_help(runtime_hint.map_or("", compat::MissingRuntime::button).into());
        ui.set_launcher_update_status(self.launcher_update_message.clone().into());
        ui.set_launcher_update_available(self.launcher_available.is_some() || self.launcher_update.is_some());
        ui.set_manage_installed(self.active.is_some());
        ui.set_manage_allowed(self.can_maintain());
        ui.set_desktop_launcher_action(self.desktop_action.map_or("", |action| action.label()).into());
        ui.set_desktop_launcher_status(self.desktop_status.as_str().into());
        ui.set_desktop_available(self.can_maintain() && !self.launcher_update_busy && self.launcher_update.is_none());
        let managed_path = self.active.as_ref().and_then(|v| install::executable_path(&self.folder, v).ok())
            .and_then(|p| p.parent().map(Path::to_owned)).unwrap_or_else(|| self.folder.clone());
        ui.set_manage_location(managed_path.to_string_lossy().into_owned().into());
        let can_check_launcher = self.can_query_launcher();
        ui.set_launcher_can_check(can_check_launcher);
        ui.set_launcher_offer_in_app(self.launcher_available.as_ref()
            .is_some_and(distribution::Update::can_prepare_in_app));
        ui.set_launcher_can_apply(self.can_apply_launcher_update());
        ui.set_launcher_update_ready(self.launcher_update.is_some());
        let (game, launcher) = self.startup_updates.ready().unwrap_or_default();
        let game = self.remote.as_ref().filter(|candidate| Some(candidate.asset_id) == game
            && self.newer() && self.blocked_newer.is_none()
            && !matches!(self.release_diagnostic, Some(ReleaseDiagnostic::CheckFailed(_))));
        let launcher = self.launcher_available.as_ref()
            .filter(|offer| Some(offer.version.as_str()) == launcher);
        ui.set_startup_game_update(game.map_or("", |offer| offer.tag.as_str()).into());
        ui.set_startup_launcher_update(launcher.map_or("", |offer| offer.version.as_str()).into());
        ui.set_startup_launcher_action_enabled(launcher.is_some() && can_check_launcher);
        ui.set_startup_launcher_in_app(launcher.is_some_and(|offer| self.launcher_update_supported
            && offer.can_prepare_in_app()));
        ui.set_startup_game_action_enabled(game.is_some() && self.busy == Busy::Idle
            && ui.get_action_enabled());
        ui.set_runtime_proton(runtime_hint == Some(compat::MissingRuntime::Proton));
        ui.set_runtime_hint(match runtime_hint {
            Some(compat::MissingRuntime::Wine) => "Wine não encontrado",
            Some(compat::MissingRuntime::Proton) => "umu-run não encontrado",
            None => "",
        }.into());
        ui.set_confirm_recovery(
            self.rollback_until
                .is_some_and(|(_, until)| Instant::now() < until),
        );
        ui.set_busy(self.busy != Busy::Idle);
        ui.set_restoring(self.busy == Busy::Restoring);
        ui.set_download_running(downloading);
        ui.set_release_channel(if self.remote.is_some() {
            if self.available_beta { "Beta" } else { "Estável" }
        } else { "" }.into());
        ui.set_transfer_stage(stage);
        if ui.get_install_open() {
            let choose = self.active.is_none() && self.anchor == self.folder;
            ui.set_first_install(choose);
            ui.set_picker_busy(self.picker_busy);
            ui.set_other_folder(self.initial_path.is_some() || !self.picker_notice.is_empty());
            let mut space = self.install_offer_space;
            let path = if let Some((path, available)) = &self.initial_path {
                if let Some(s) = &mut space {
                    s.cached = 0;
                    s.available = Some(*available);
                }
                path
            } else { &self.folder };
            ui.set_install_folder(path.to_string_lossy().into_owned().into());
            if let Some(info) = space {
                let total = format!("{:.1} MiB", info.download as f64 / 1048576.0);
                ui.set_install_size(if info.cached > 0 {
                    format!("{} · {:.1} MiB em cache", total, info.cached as f64 / 1048576.0)
                } else { total }.into());
            }
            ui.set_install_can_confirm(!self.picker_busy && self.picker_notice.is_empty() && space.is_some_and(install::InstallSpace::can_confirm));
            let bytes = |n: u64| format!("{:.2} GiB", n as f64 / 1073741824.0);
            ui.set_install_space_text(space.map_or_else(|| "Calculando espaço no disco e tamanho do pacote…".into(), |space| {
                let expanded = space.expanded.map_or("não informado".into(), |size| format!("~{}", bytes(size)));
                let need = if space.expanded.is_some() { format!("~{}", bytes(space.required())) }
                    else { format!("mín. {} + jogo", bytes(space.required())) };
                let free = space.available.map_or("indisponível".into(), bytes);
                format!("Jogo instalado: {expanded} · Temporário (inclui download): {need}\nLivre na unidade: {free}")
            }).into());
            ui.set_install_space_warning(if self.picker_busy {
                "Conferindo a pasta…".into()
            } else if !self.picker_notice.is_empty() {
                self.picker_notice.as_str().into()
            } else { space.map_or(String::new(), |space| {
                if !space.can_confirm() && choose { "Sem espaço. Escolha uma pasta em outra unidade.".into() }
                else if !space.can_confirm() { "Libere espaço ou mova a instalação em Ferramentas.".into() }
                else if space.expanded.is_some() && space.available.is_some_and(|free| free <= space.required()) {
                    "A estimativa pode não caber. Libere espaço ou use outra unidade.".into()
                } else { "".into() }
            }).into() });
        }
        if let Some((label, warning, _)) = &self.toast {
            ui.set_toast_text(label.as_str().into());
            ui.set_toast_warning(*warning);
        } else {
            ui.set_toast_text("".into());
        }
        ui.set_can_cancel_transfer(downloading && phase == TRANSFER_OPEN);
        ui.set_can_pause_transfer(self.can_pause() && phase == TRANSFER_OPEN);
        ui.set_pausing(downloading && phase == TRANSFER_PAUSED);
        ui.set_committing_transfer(committing);
        ui.set_can_repair(
            !self.prefs.offline && self.busy == Busy::Idle
                && !self.launch_pending
                && self.profile_error.is_none()
                && !running
                && !self.friends_helper
                && self.repairable(),
        );
        ui.set_can_rollback(
            self.busy == Busy::Idle
                && !self.launch_pending
                && self.profile_error.is_none()
                && !running
                && !self.friends_helper
                && self.disk_snapshot.as_ref().is_some_and(|disk| disk.has_previous),
        );
        ui.set_rollback_explanation(rollback_hint(
            self.disk_snapshot.as_ref().map(|v| v.has_previous), ui.get_can_rollback()
        ).into());
        let seconds = remaining_wait(self.rate_limited_until, Instant::now());
        ui.set_refresh_wait(if seconds > 0 { format!("Aguarde {seconds} s").into() } else { "".into() });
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
        ui.set_status_text(if self.close_pending {
            "Aguardando a operação terminar para fechar com segurança…".into()
        } else {
            self.profile_error
                .as_ref()
                .filter(|_| self.busy == Busy::Idle)
                .map_or(self.message.as_str(), |e| e.as_str())
                .into()
        });
        ui.set_version_text(
            self.active
                .as_ref()
                .map(|i| i.tag.as_str())
                .unwrap_or("Não instalado")
                .into(),
        );

        let diagnostic = self.release_diagnostic.as_ref();
        ui.set_release_diagnostic(
            diagnostic
                .map(|d| d.detail(self.platform))
                .unwrap_or_default()
                .into(),
        );
        ui.set_has_release_link(
            diagnostic
                .and_then(ReleaseDiagnostic::release_url)
                .is_some(),
        );
        let visible = self
            .remote
            .as_ref()
            .map(|r| r.tag.as_str())
            .unwrap_or_else(|| {
                if self.busy == Busy::Checking {
                    "Consultando releases"
                } else {
                    diagnostic.map_or("Não verificado", ReleaseDiagnostic::label)
                }
            });
        ui.set_available_text(visible.into());
        let info = self
            .radar
            .as_ref()
            .and_then(|r| r.notes.as_deref())
            .unwrap_or(if self.remote.is_some() {
                "A release não publicou notas."
            } else {
                "As notas aparecem aqui quando há um pacote reconhecido."
            });
        let grouped = |rows: Option<&Vec<String>>, fallback: &str| -> String {
            rows.filter(|rows| !rows.is_empty())
                .map(|rows| {
                    rows.iter()
                        .map(|row| format!("• {row}"))
                        .collect::<Vec<_>>()
                        .join("\n")
                })
                .unwrap_or_else(|| fallback.to_owned())
        };
        ui.set_release_notes(info.into());
        ui.set_radar_size(
            self.radar
                .as_ref()
                .map(|r| r.download_size_label())
                .unwrap_or_else(|| "Não disponível".into())
                .into(),
        );
        ui.set_radar_cities(
            grouped(
                self.radar.as_ref().map(|r| &r.city_changes),
                "Nenhuma cidade detalhada nas notas.",
            )
            .into(),
        );
        ui.set_radar_missions(
            grouped(
                self.radar.as_ref().map(|r| &r.mission_changes),
                "Nenhuma missão detalhada nas notas.",
            )
            .into(),
        );
    }

    fn refresh_friends(&mut self, sender: mpsc::Sender<Notification>, allow_helper: bool) {
        if self.prefs.offline {
            self.friends_status = "Modo offline. A lista só sincroniza quando voltar online.".into();
            return;
        }

        if self.close_pending || self.launch_pending || self.friends_loading
            || self.recovery_pending
            || self.profile_error.is_some()
            || self.busy == Busy::Restoring
            || (self.busy == Busy::Downloading && !self.game_running())
        {
            return;
        }
        self.friends_loading = true;
        let allow_helper = allow_helper && !self.active.as_ref().is_some_and(|v| compat::uses_compat(&v.executable));
        self.friends_helper = allow_helper && !self.game_running();
        let cancel = Arc::new(AtomicBool::new(false));
        self.friends_cancel = Some(Arc::clone(&cancel));
        self.friends_status = "Consultando a lista do mesmo jogador da Unity…".into();
        self.next_friends_refresh = Instant::now() + Duration::from_secs(25);
        let root = self.folder.clone();
        let installed = self.active.clone();
        let game_open = self.game_running();
        let epoch = self.friends_epoch;
        let channel = self.social_channel.clone();
        std::thread::spawn(move || {
            let reply = costa_livre_launcher::social::refresh_with_channel(
                &root,
                installed.as_ref(),
                game_open,
                allow_helper,
                &cancel,
                channel.as_deref(),
            );
            let _ = sender.send(Notification::Friends(epoch, reply));
        });
    }

    fn social_action(&mut self, tx: mpsc::Sender<Notification>, verb: &str, target: &str) {
        if self.friends_loading || self.close_pending || self.launch_pending || self.prefs.offline
            || !self.game_running() || self.friends_stale || self.profile_error.is_some()
            || self.friends_live_until.is_none_or(|ttl| Instant::now() >= ttl) { return; }
        let (Some(channel),Some(snapshot),Some(installed)) =
            (self.social_channel.clone(), self.friends.as_ref(), self.active.clone()) else { return; };
        let command = match snapshot.action(verb, target, costa_livre_launcher::invite_link::utc()) {
            Ok(command) => command,
            Err(error) => { self.toast(error.to_string(), true); return; }
        };
        self.friends_loading = true;
        self.friends_status = "Confirmando com o jogo…".into();
        let cancel = Arc::new(AtomicBool::new(false));
        self.friends_cancel = Some(Arc::clone(&cancel));
        let root = self.folder.clone();
        let epoch = self.friends_epoch;
        std::thread::spawn(move || {
            let result = channel.send(&root, &installed, command, &cancel);
            let _ = tx.send(Notification::SocialAction(epoch, result));
        });
    }

    fn receive_room_link(&mut self, value: &str) -> bool {
        use costa_livre_launcher::invite_link as link;
        match link::Pending::parse(value, link::utc()).and_then(|p| { link::store(&self.anchor, &p)?; Ok(p) }) {
            Ok(p) => {
                self.room_link_revision = self.room_link_revision.wrapping_add(1);
                self.pending_room_link = Some(p);
                self.room_link_notice.clear();
                true
            }
            Err(error) => { self.toast(error.to_string(), true); false }
        }
    }

    fn room_link_state(&self) -> (String, bool) {
        use costa_livre_launcher::invite_link as link;
        let Some(p) = &self.pending_room_link else {
            return ("Cole um link de sala para preparar um convite.".into(), false);
        };
        if p.expires <= link::utc() { return ("O convite expirou. Peça um link novo.".into(), false); }
        if self.prefs.offline { return ("Convite salvo. Volte ao modo online para entrar.".into(), false); }
        if self.integrity_blocked || self.recovery_pending {
            return ("Verifique ou repare a instalação antes de abrir o convite.".into(), false);
        }
        if self.active.as_ref().is_none_or(|v| v.tag != p.tag) {
            return (format!("Convite salvo para {}. Confira a versão em Versões e atualize pela aba Jogo.", p.tag), false);
        }
        if self.game_running() { return ("O jogo já está aberto. Feche-o ou use Online → Amigos para entrar.".into(), false); }
        let exe = self.active.as_ref().and_then(|v| install::executable_path(&self.folder, v).ok());
        match self.room_link_support.as_ref().filter(|(path, _)| Some(path) == exe.as_ref()) {
            None => return ("Convite salvo. Verificando suporte da build a links…".into(), false),
            Some((_, false)) => return ("O convite continua salvo. A build instalada ainda não aceita links.".into(), false),
            Some((_, true)) => {}
        }
        let suffix = p.code.get(p.code.len().saturating_sub(3)..).unwrap_or("—");
        (format!("Sala …{suffix} · versão {}. O jogo vai validar a entrada.", p.tag),
            !self.close_pending && !self.launch_pending && self.busy == Busy::Idle && !self.friends_helper)
    }

    fn live_card(&self, ui: &Launcher, inbox: bool, step: bool, selected: Option<&str>) {
        let previous = if inbox { ui.get_offer() } else { ui.get_recipient() };
        // Select by the signed per-room handle, never by a changing list index.
        // A removed selection must stay blank even across successive refreshes.
        let wanted = selected.unwrap_or(previous.id.as_str());
        let initial = wanted.is_empty() && previous.label.is_empty();
        let mut card = SocialCard::default();
        let mut count = 0;
        let current = self.friends.as_ref().filter(|s|
            s.presence().is_some() && !self.friends_stale && self.game_running() &&
            !self.prefs.offline && self.profile_error.is_none());
        if let Some(snapshot) = current {
            let mut found = false;
            let mut index = 0;
            let mut visit = |id: &str, label: &str, detail: &str, withdraw: bool| {
                if id.is_empty() { return; }
                if (count == 0 && (step || initial)) ||
                    (!step && wanted == id) || (step && found) {
                    index = count + 1;
                    card = SocialCard { id: id.into(), label: label.into(), detail: detail.into(), withdraw };
                }
                found = wanted == id;
                count += 1;
            };
            if inbox {
                let now = costa_livre_launcher::invite_link::utc();
                for i in snapshot.invites.iter().filter(|i| i.expires > now) {
                    visit(&i.id,&i.sender,&i.room,false);
                }
            } else {
                for f in &snapshot.friends {
                    visit(&f.target,&f.name,f.visible_presence().0,f.withdraw);
                }
            }
            if index == 0 && !initial {
                // Never silently substitute a different recipient after a list refresh.
                card.label = "Escolha novamente".into();
                card.detail = "A lista mudou".into();
            } else if count > 1 {
                card.detail = format!("{index}/{count} · {}",card.detail).into();
            }
        }
        let rotate = count > 1 || (count == 1 && card.id.is_empty());
        if inbox {
            ui.set_offer(card);
            ui.set_more_offers(rotate);
            ui.set_offer_joinable(current.is_some_and(|s| s.joinable));
        } else {
            ui.set_recipient(card);
            ui.set_more_recipients(rotate);
        }
    }

    fn paint_friends(&self, ui: &Launcher) {
        let (link_status, can_open) = self.room_link_state();
        ui.set_pending_room_text(if self.room_link_notice.is_empty() { link_status } else { self.room_link_notice.clone() }.into());
        ui.set_pending_room_ready(can_open && self.room_link_notice.is_empty());
        ui.set_has_pending_room(self.pending_room_link.is_some());
        if self.painted_friends_revision.get() != Some(self.friends_revision) {
            let rows = self.friends.as_ref().map(|snapshot| &snapshot.friends);
            let live = self.friends.as_ref().is_some_and(|s| s.live) && !self.friends_stale;
            let authorized = live && self.friends.as_ref().is_some_and(|s| s.presence().is_some());
            let model = rows
                .into_iter()
                .flatten()
                .map(|f| {
                    let (detail, online) = if live { f.visible_presence() } else { ("Presença não confirmada", false) };
                    FriendRow {
                        label: f.name.clone().into(), detail: detail.into(), online,
                        target: (if authorized { f.target.as_str() } else { "" }).into(),
                    }
                })
                .collect::<Vec<_>>();
            ui.set_friends_rows(slint::ModelRc::new(slint::VecModel::from(model)));
            self.live_card(ui, true, false, None);
            self.live_card(ui, false, false, None);
            self.painted_friends_revision
                .set(Some(self.friends_revision));
        }
        let presence = self.friends.as_ref()
            .filter(|_| !self.prefs.offline && !self.friends_stale && self.game_running() && self.profile_error.is_none())
            .and_then(|s| s.presence());
        ui.set_presence_current(presence.map_or(-1, |p| p.0));
        ui.set_presence_changing(presence.is_some_and(|p| p.1));
        ui.set_social_message(self.friends_status.clone().into());
        ui.set_social_profile(self.friends.as_ref().filter(|_| !self.prefs.offline)
            .map(|snapshot| format!("Conta Unity •{}", snapshot.owner_suffix()))
            .unwrap_or_else(|| "Conta não sincronizada".into()).into());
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
        ui.set_social_sync_enabled(
            !self.prefs.offline && !self.launch_pending && !self.friends_loading
                && self.profile_error.is_none()
                && self.busy != Busy::Restoring
                && (self.busy != Busy::Downloading || self.game_running()),
        );
    }

    fn alternative_runner(&self) -> Option<compat::Runner> {
        if self.launch_diagnostic.is_none() || !self.can_maintain() {
            return None;
        }
        let snapshot = self.disk_snapshot.as_ref()?;
        if snapshot.active != active_identity(self.active.as_ref()) {
            return None;
        }
        snapshot.alternate
    }

    fn retry_alternative(&mut self, tx: &mpsc::Sender<Notification>) {
        let Some(expected) = self.alternative_runner() else { return; };
        // Re-check even when the button was painted from a cached disk probe.
        if compat::available_alternative(&self.folder) != Some(expected) {
            self.refresh_disk_now();
            self.toast("O outro runtime não está mais disponível.", true);
            return;
        }
        self.switch_runtime(expected, true, tx.clone());
    }

    fn switch_runtime(&mut self, runner: compat::Runner, replay: bool, tx: mpsc::Sender<Notification>) {
        if !self.can_maintain() { return; }
        self.busy = Busy::Restoring;
        self.maintenance_status = format!("Conferindo o perfil {}…", runner.label());
        let path = self.folder.clone();
        let lock = self.launcher_lock.clone();
        std::thread::spawn(move || {
            let _lock = lock;
            let result = compat::set_runner(&path, runner);
            let _ = tx.send(Notification::RuntimeSwitched(runner, replay, result));
        });
    }

    fn open_player_log(&self, tx: &mpsc::Sender<Notification>) {
        let generation = self.launch_generation;
        let Some((exe, started)) = self.launch_reference.clone() else { return; };
        let folder = self.folder.clone();
        let tx = tx.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<()> {
                let path = launcher_health::current_player_log(&folder, &exe, started)
                    .context("Esta tentativa ainda não gerou um Player.log novo.")?;
                let path = path.canonicalize()?;
                #[cfg(windows)]
                let status = Command::new("notepad.exe").arg(path).spawn();
                #[cfg(not(windows))]
                let status = Command::new("xdg-open").arg(path).status();
                #[cfg(windows)]
                status.context("não consegui abrir o Bloco de Notas")?;
                #[cfg(not(windows))]
                anyhow::ensure!(status.context("não consegui abrir o visualizador de texto")?.success(),
                    "o sistema não conseguiu abrir o log");
                Ok(())
            })();
            let _ = tx.send(Notification::PlayerLogOpened(generation, result));
        });
    }

    fn play(&mut self, tx: &mpsc::Sender<Notification>) {
        self.play_request(tx, None);
    }

    fn play_invite(&mut self, tx: &mpsc::Sender<Notification>) {
        if !self.room_link_notice.is_empty() || !self.room_link_state().1 { return; }
        let Some(pending) = self.pending_room_link.clone() else { return; };
        let Some(exe) = self.active.as_ref().and_then(|v| install::executable_path(&self.folder, v).ok()) else { return; };
        if !costa_livre_launcher::invite_link::game_supports(&exe) {
            self.room_link_notice = "Essa build não aceita links. O convite continua salvo; instale a build compatível.".into();
            return;
        }
        self.room_link_notice.clear();
        self.play_request(tx, Some(pending));
    }

    fn play_request(&mut self, tx: &mpsc::Sender<Notification>, room: Option<costa_livre_launcher::invite_link::Pending>) {
        if self.hd_pack_working || self.launch_pending || self.close_pending || self.game_running() || self.recovery_pending || self.integrity_blocked
            || self.busy == Busy::Restoring
            || (self.busy == Busy::Downloading
                && (!self.prefs.background_downloads
                    || self.transfer_phase.load(Ordering::Acquire) == TRANSFER_COMMITTING))
            || self.friends_helper
        {
            return;
        }
        match self.profile_in_use() {
            Ok(false) => {}
            Ok(true) => {
                self.message = "O jogo já está aberto em outra janela.".into();
                return;
            }
            Err(e) => {
                self.profile_error = Some(format!("Perfil inacessível: {e:#}"));
                return;
            }
        }
        let Some(version) = self.active.clone() else { return; };
        let folder = self.folder.clone();
        let invite_mailbox = self.anchor.clone();
        let args = game_quality::Profile::from_index(self.prefs.game_quality).args(self.prefs.low_profile);
        let lock = Arc::clone(&self.launcher_lock);
        let tx = tx.clone();
        self.missing_runtime = None;
        self.launch_generation = self.launch_generation.wrapping_add(1);
        self.launch_diagnostic = None;
        self.pending_exit = None;
        self.toast = None;
        self.launch_pending = true;
        let override_warning = self.allow_older_once.take().is_some_and(|(dir, until)|
            dir == version.directory && Instant::now() < until);
        self.launch_reference = install::executable_path(&folder, &version).ok().map(|exe| (exe, SystemTime::now()));
        if self.busy != Busy::Downloading {
            self.message = "Verificando os arquivos do jogo…".into();
        }
        std::thread::spawn(move || {
            let _lock = lock;
            let result = (|| -> Result<_> {
                game_process::integrity::ensure_launchable(&folder, &version)?;
                anyhow::ensure!(!game_process::profile::probe_for_launch(&folder)?,
                    "o jogo já está aberto no perfil selecionado");
                if !override_warning {
                    match saves::version_warning(&folder, &version) {
                        Ok(Some(warning)) => return Err(OlderSave(warning).into()),
                        Ok(None) => {},
                        Err(_) => return Err(OlderSave(
                            "Não consegui confirmar a versão dos seus saves. Faça backup antes de jogar.".into()
                        ).into()),
                    }
                }
                let observation = saves::begin_observation(&folder, &version).ok();
                use costa_livre_launcher::invite_link as link;
                let mut command_args = args.to_vec();
                if link::valid_tag(&version.tag) {
                    command_args.extend([link::RELEASE_FLAG, version.tag.as_str()]);
                }
                let expiry;
                if let Some(ref pending) = room {
                    anyhow::ensure!(pending.tag == version.tag && pending.expires > link::utc(), "Convite expirado ou incompatível.");
                    expiry = pending.expires.to_string();
                    command_args.extend([link::HANDOFF_FLAG, pending.code.as_str(), expiry.as_str()]);
                }
                // Failure to establish an ephemeral key must not break offline play.
                let channel = costa_livre_launcher::social::Channel::generate().ok().map(Arc::new);
                let launch = || install::launch_measured(&folder, &version, &command_args, channel.as_deref());
                let child = if let Some(pending) = room.as_ref() {
                    link::consume_for_launch(&invite_mailbox, pending, launch)?
                } else { launch()? };
                Ok((child, observation, channel))
            })();
            let _ = tx.send(Notification::Launched(result));
        });
    }

    fn check(&mut self, events: mpsc::Sender<Notification>) {
        if self.prefs.offline || self.recovery_pending || self.busy != Busy::Idle
            || self.rate_limited_until.is_some_and(|until| Instant::now() < until) {
            return;
        }
        self.busy = Busy::Checking;
        self.catalog_request_invalidated = false;
        self.next_check = Instant::now() + Duration::from_secs(600);
        self.message = "Consultando releases oficiais…".into();
        let beta = self.prefs.beta;
        #[cfg(test)]
        if let Some(notification) = desktop_journey_tests::catalog(beta) {
            let _ = events.send(notification);
            return;
        }
        std::thread::spawn(move || {
            let result = release::client().and_then(|c| release::check_availability(&c, beta));
            let _ = events.send(Notification::Checked { beta, result });
        });
    }

    fn start_install(&mut self, events: mpsc::Sender<Notification>) {
        self.start_install_job(events, false);
    }

    fn start_install_job(&mut self, events: mpsc::Sender<Notification>, repair: bool) {
        let may_download_while_playing = !repair
            && self.prefs.background_downloads && self.active_complete() && self.newer();
        if self.prefs.offline || self.recovery_pending || self.busy != Busy::Idle
            || self.friends_helper || self.launch_pending || self.close_pending {
            return;
        }
        let stale = matches!(self.release_diagnostic, Some(ReleaseDiagnostic::CheckFailed(_)));
        if let Some(until) = self.rate_limited_until
            && until > Instant::now() {
            self.message = format!("GitHub limitou as consultas. Tente novamente em {} s.",
                until.saturating_duration_since(Instant::now()).as_secs().saturating_add(1));
            return;
        }
        match self.profile_in_use() {
            Ok(in_use) if !may_download_while_playing && (in_use || self.game_running()) => return,
            Ok(_) => {}
            Err(e) => {
                self.profile_error = Some(format!("Perfil inacessível: {e:#}"));
                return;
            }
        }
        self.install_checked_intact = false;
        let repair_target = if repair { self.active.clone() } else { None };
        let candidate = if repair { None } else { self.remote.clone() };
        let Some(target) = repair_target.as_ref().map(|v| v.tag.as_str())
            .or_else(|| candidate.as_ref().map(|v| v.tag.as_str())) else { return; };
        let target = target.to_owned();
        let key = candidate.as_ref().and_then(|c| install::download_fingerprint(c).ok());
        if self.prefs.paused_download.is_some() && self.prefs.paused_download == key {
            let mut next = self.prefs.clone();
            next.paused_download = None;
            if let Err(e) = write_preferences(&self.folder, &next) {
                self.message = format!("Não consegui salvar a retomada. O download continua pausado: {e}");
                return;
            }
            self.prefs = next;
        }
        self.transfer_key = key;
        if self.friends_loading {
            self.cancel_pending_friends();
            self.friends_status = "Sincronização pausada para iniciar a instalação.".into();
        }
        let operation = if repair { Operation::Repair } else if self.active.is_some() { Operation::Update } else { Operation::Install };
        self.active_transfer = Some((operation, target.clone()));
        self.busy = Busy::Downloading;
        self.progress = 0.0;
        self.message = if repair { format!("Verificando a versão {target} para reparar…") }
            else { format!("Baixando {target}…") };
        self.cancel.store(false, Ordering::Relaxed);
        self.transfer_phase.store(TRANSFER_OPEN, Ordering::Release);
        let cancel = Arc::clone(&self.cancel);
        let folder = self.folder.clone();
        let rate = self.prefs.download_rate.min(10240);
        let phase = Arc::clone(&self.transfer_phase);
        std::thread::spawn(move || {
            let result = (|| -> Result<_> {
                let mut repair_plan = None;
                let candidate = if let Some(installed) = &repair_target {
                    let candidate = release::check_repair_asset(
                        &release::client()?, &installed.tag, installed.asset_id,
                        install::platform_for_executable(&installed.executable).context("formato do jogo instalado desconhecido")?,
                    )?;
                    if install::same_repair_package(installed, &candidate) {
                        let estimate = match game_process::profile::lease_library(&folder) {
                            Ok(lease) => {
                                anyhow::ensure!(!game_process::running(&folder)?, "feche o jogo antes de verificar o reparo");
                                game_process::integrity::estimate_repair_checked(&folder, installed, &candidate, &cancel, &lease)?
                            }
                            // Older Windows players may need the verified staged
                            // Windows helper; download now rather than re-opening
                            // the installed game without knowing the profile.
                            Err(error) if game_process::profile::windows_helper_required(&error) => None,
                            Err(error) => return Err(error),
                        };
                        if let Some(estimate) = estimate {
                            if estimate.files == 0 {
                                let version = complete_intact_repair(&phase, installed.clone())?;
                                let _ = events.send(Notification::RepairIntact(version));
                                return Ok(None);
                            }
                            repair_plan = Some(format!("Reparo: {} arquivo(s), {:.2} MiB. A release exige baixar o pacote inteiro.",
                                estimate.files, estimate.bytes as f64 / 1048576.0));
                        }
                    }
                    anyhow::ensure!(!cancel.load(Ordering::Relaxed), "reparo cancelado");
                    if candidate.asset_id != installed.asset_id {
                        let _ = events.send(Notification::Progress(0.0,
                            format!("Reparando {} com o pacote oficial republicado.", installed.tag)));
                    }
                    candidate
                } else {
                    let candidate = candidate.context("pacote não selecionado")?;
                    if stale {
                        let checked = release::check_installed_asset(&release::client()?, &candidate.tag, candidate.asset_id)?;
                        anyhow::ensure!(checked.sha256 == candidate.sha256,
                            "o catálogo mudou; consulte as releases antes de instalar");
                        checked
                    } else {
                        candidate
                    }
                };
                reliability::begin_transfer(&folder, &candidate, operation)?;
                let c = release::download_client()?;
                if let Some(plan) = &repair_plan { let _ = events.send(Notification::Progress(0.0, plan.clone())); }
                install::prepare(&folder, &c, &candidate, &cancel, rate, |p, s| {
                    let status = match &repair_plan {
                        Some(plan) if p < 0.725 => format!("{s} · {plan}"),
                        _ => s,
                    };
                    let _ = events.send(Notification::Progress(p, status));
                }).map(|staged| Some(if repair { staged.for_repair() } else { staged }))
            })();
            match result {
                Ok(Some(prepared)) => { let _ = events.send(Notification::Prepared(Ok(prepared))); }
                Ok(None) => {}
                Err(error) => { let _ = events.send(Notification::Prepared(Err(error))); }
            }
        });
    }

    fn can_query_launcher(&self) -> bool {
        !self.prefs.offline && !self.desktop_working && !self.launcher_update_busy && self.launcher_update.is_none()
    }

    fn check_launcher_catalog(&mut self, tx: mpsc::Sender<Notification>) {
        if !self.can_query_launcher() { return; }
        self.launcher_update_busy = true;
        self.launcher_update_message = "Buscando nova versão do launcher…".into();
        let startup = self.startup_updates.waiting_launcher();
        std::thread::spawn(move || {
            let _ = tx.send(Notification::LauncherCatalog { startup, result: distribution::check_offer() });
        });
    }

    fn uninstall_game(&mut self, tx: mpsc::Sender<Notification>) {
        if !self.can_maintain() || game_process::profile::probe(&self.folder).unwrap_or(true) {
            self.maintenance_status = "Feche o jogo ou aguarde a tarefa atual.".into();
            return;
        }
        let Some(expected) = self.active.clone() else { return; };
        let root = self.folder.clone();
        let lock = self.launcher_lock.clone();
        self.busy = Busy::Restoring;
        self.maintenance_status = "Removendo as versões gerenciadas…".into();
        std::thread::spawn(move || {
            let result = (|| {
                storage_tools::library::ensure_identity(&root)?;
                install::uninstall_registered(&root, &expected, &lock)
            })();
            let _ = tx.send(Notification::Uninstalled(result));
        });
    }

    fn check_launcher_update(&mut self, tx: mpsc::Sender<Notification>) {
        if !self.can_query_launcher() { return; }
        let Some(offer) = self.launcher_available.clone() else {
            self.check_launcher_catalog(tx);
            return;
        };
        if !self.launcher_update_supported || !offer.can_prepare_in_app() {
            open_browser(offer.release_url(), false, tx);
            return;
        }
        self.launcher_update_busy = true;
        self.launcher_update_message = format!("Baixando o launcher {}…", offer.version);
        let folder = self.folder.clone();
        std::thread::spawn(move || {
            let _ = tx.send(Notification::LauncherUpdate(distribution::prepare(&folder, offer)));
        });
    }

    fn can_apply_launcher_update(&self) -> bool {
        !self.close_pending && !self.launch_pending && !self.friends_loading
            && self.busy == Busy::Idle && !self.game_running()
            && self.launcher_update.is_some()
    }

    fn device_request_current(&self, generation: u64) -> bool {
        self.device_download_busy && generation == self.device_download_generation
            && !self.prefs.offline && !self.close_pending
    }

    fn install_hd_pack(&mut self, tx: mpsc::Sender<Notification>) {
        if self.prefs.offline || !self.can_maintain() || self.launcher_update_busy || self.integrity_blocked {
            return;
        }
        let Some(version) = self.active.clone() else { return; };
        self.busy = Busy::Downloading;
        self.hd_pack_working = true;
        self.progress = 0.0;
        self.hd_pack_status = "Preparando o download opcional…".into();
        self.message = self.hd_pack_status.clone();
        self.cancel = Arc::new(AtomicBool::new(false));
        self.transfer_phase = Arc::new(AtomicU8::new(TRANSFER_OPEN));
        let cancel = self.cancel.clone();
        let phase = self.transfer_phase.clone();
        let root = self.folder.clone();
        let guard = self.launcher_lock.clone();
        std::thread::spawn(move || {
            let _guard = guard;
            let result = hd_pack::download(&root, &version, &cancel,
                || claim_transfer(&phase, TRANSFER_COMMITTING),
                |fraction, status| {
                    // The common UI reserves .72–.73 for verification.
                    let progress = if fraction >= 0.94 { 0.73 } else { fraction * 0.8 };
                    let _ = tx.send(Notification::Progress(progress, status.into()));
                });
            let _ = tx.send(Notification::HdPackDone(result));
        });
    }

    fn begin_device_request(&mut self, status: String) -> Option<u64> {
        if self.prefs.offline || self.device_download_busy || self.close_pending { return None; }
        self.device_download_generation = self.device_download_generation.wrapping_add(1);
        self.device_download_busy = true;
        self.device_download_status = status;
        Some(self.device_download_generation)
    }

    fn handle(&mut self, event: Notification, tx: &mpsc::Sender<Notification>) {
        match event {
            Notification::DesktopDone(result) => {
                self.busy = Busy::Idle;
                self.desktop_working = false;
                self.desktop_status = match result {
                    Ok(message) => {
                        self.desktop_action = None;
                        message.to_owned()
                    }
                    Err(error) => format!("{error:#}"),
                };
            }
            // Completed pixel buffers belong to the window, not to the model.
            Notification::QualityPreviews(..) => {}
            Notification::PcReportExported(result) => {
                self.pc_export_busy = false;
                self.pc_export_status = match result {
                    Ok(path) => format!("Relatório salvo em {}", path.display()),
                    Err(_) => "Não foi possível salvar o relatório. Confira permissões e espaço.".into(),
                };
            }
            Notification::PcInventoryDone(revision, result) => {
                self.pc_check_job.take();
                if self.pc_check_revision == revision {
                    self.pc_check_ready = true;
                    self.pc_check_summary = result.details;
                    self.pc_check_title = result.title.into();
                    self.pc_check_advice = result.advice;
                    self.pc_check_video_block = result.video_block;
                }
            }
            Notification::PcVideoDone(revision, result) => {
                self.pc_check_job.take();
                if self.pc_check_revision == revision {
                    self.pc_check_video = result;
                }
            }
            Notification::FolderPreview(epoch, result) => {
                if self.picker_epoch != epoch || self.install_offer.is_none() { return; }
                self.picker_busy = false;
                match result {
                    Ok(Some(preview)) => {
                        self.initial_path = Some(preview);
                        self.picker_notice.clear();
                    }
                    Ok(None) => self.picker_notice.clear(),
                    Err(e) => self.picker_notice = format!("Pasta não alterada: {e}"),
                }
            }
            Notification::FolderChosen(result, shortcut) => {
                self.busy = Busy::Idle;
                match result {
                    Ok((folder, lock)) => {
                        if self.folder != folder { self.invalidate_pc_inventory(); }
                        self.folder = folder;
                        self.launcher_lock = lock;
                        self.disk_snapshot = None;
                        self.refresh_disk_now();
                        self.launcher_update = None;
                        self.advance_social_session();
                        self.message = "Pasta escolhida. Inicie a instalação quando estiver pronto.".into();
                        if !self.close_pending && !self.prefs.offline {
                            self.start_install(tx.clone());
                            self.shortcut_after_install = shortcut && self.busy == Busy::Downloading;
                        }
                    }
                    Err(e) => {
                        self.message = format!("Não foi possível usar a pasta: {e:#}");
                        self.toast("Pasta não alterada. Confira os detalhes em Versões.", true);
                    }
                }
            }
            Notification::InstallSpace(offer, space) => {
                if self.install_offer.as_ref() == Some(&offer) {
                    self.install_offer_space = Some(space);
                }
            }
            Notification::RepairIntact(version) => {
                if self.transfer_phase.load(Ordering::Acquire) != TRANSFER_COMMITTING {
                    self.finish_install(Err(anyhow::anyhow!("reparo cancelado antes da conclusão")));
                    return;
                }
                self.install_checked_intact = true;
                self.finish_install(Ok(version));
            }
            Notification::DiskProbe(folder, revision, snapshot, profile) => {
                self.disk_probe_pending = false;
                if self.folder != folder || self.process_probe_revision != revision
                    || snapshot.active != active_identity(self.active.as_ref())
                {
                    return;
                }
                if let Some(old) = self.missing_runtime
                    && snapshot.valid && snapshot.missing_runtime != Some(old)
                {
                    let previous = old.to_string();
                    if self.message == previous {
                        self.message = "O ambiente mudou. Tente abrir o jogo novamente.".into();
                    }
                    if self.launch_diagnostic.as_deref().is_some_and(|d| d.ends_with(&previous)) {
                        self.launch_diagnostic = None;
                    }
                    self.missing_runtime = None;
                }
                self.disk_snapshot = Some(snapshot);
                if let Some(profile) = profile {
                    let was_running = self.game_running();
                    match profile {
                        Ok(running) => {
                            let compat_exit = self.child.is_none()
                                && (self.process_verifying || self.game_external)
                                && self.active.as_ref().is_some_and(|v| compat::uses_compat(&v.executable));
                            if compat_exit && !running && !self.compat_exit_first_idle {
                                // A detached runtime may still be starting the player.
                                self.compat_exit_first_idle = true;
                                self.process_verifying = true;
                                return;
                            }
                            self.compat_exit_first_idle = false;
                            self.process_verifying = false;
                            self.game_external = running;
                            self.profile_error = None;
                            // A compatibility wrapper can exit before the actual player.
                            if !running && self.child.is_none() && let Some(session) = self.measurement.take() {
                                session.finish(self.pending_exit.as_ref().is_none_or(|(status, _)| status.success()));
                            }
                            if let Some((status, early)) = self.pending_exit.take() {
                                if running {
                                    // The child can be a runtime wrapper; its exit is not a crash
                                    // if the actual player still owns the profile.
                                    self.launch_diagnostic = None;
                                    if self.busy != Busy::Downloading {
                                        self.message = "O processo inicial encerrou, mas o perfil do jogo continua em uso.".into();
                                    }
                                } else {
                                    self.finish_game_exit(status, early, tx);
                                }
                            }
                            if let Some(notice) = self.process_probe_notice.take() {
                                self.recovery = None;
                                self.toast(notice, true);
                                if self.busy != Busy::Downloading {
                                    self.message = if running {
                                        "O perfil confirmou que o jogo continua em execução.".into()
                                    } else {
                                        "O perfil confirmou que o jogo já fechou.".into()
                                    };
                                }
                            }
                        }
                        Err(e) => self.profile_error = Some(format!("Não consegui verificar o perfil do jogo: {e:#}")),
                    }
                    if was_running != self.game_running() { self.advance_social_session(); }
                }
            }
            Notification::RuntimeSwitched(runner, replay, result) => {
                self.busy = Busy::Idle;
                match result {
                    Ok(()) => {
                        self.clear_launch_context();
                        self.invalidate_pc_inventory();
                        self.recovery = None;
                        self.message = format!("Perfil {} selecionado.", runner.label());
                        self.maintenance_status = format!(
                            "{} selecionado. Seus saves do outro runtime continuam no perfil anterior.", runner.label());
                        if let Some(disk) = self.disk_snapshot.as_mut() {
                            disk.runner = Some(runner.label());
                            disk.missing_runtime = None;
                            disk.alternate = None;
                        }
                        self.refresh_disk_now();
                        if replay && !self.close_pending { self.play(tx); }
                    }
                    Err(e) => {
                        self.maintenance_status = format!("Não troquei o runtime: {e:#}");
                        self.toast(self.maintenance_status.clone(), true);
                    }
                }
            }
            Notification::ActivationDeferred(prepared) => {
                self.prepared = Some(prepared);
                // The worker verified that a game or profile lease is live.
                if !self.game_running() {
                    self.game_external = true;
                    self.advance_social_session();
                }
                self.refresh_disk_now();
                self.next_activation_probe = Instant::now() + Duration::from_secs(5);
                self.message = "Arquivos verificados. Aguardando o jogo ou perfil ser liberado…".into();
            }
            Notification::Interrupted(result) => {
                use reliability::InstallCondition::*;
                self.recovery_pending = false;
                match result {
                    Ok(Some(found)) => {
                        let status = if found.activated_target {
                            "A atualização foi concluída antes da interrupção. O jogo instalado passou na verificação."
                        } else {
                            match found.current {
                                Verified => "A transferência anterior foi interrompida. A instalação ativa passou na verificação e pode ser usada.",
                                LegacyCheckOnly => "A transferência anterior foi interrompida. A build antiga tem os arquivos básicos, mas não possui inventário completo.",
                                Missing => "A transferência anterior não terminou. Não há instalação ativa; instale novamente quando quiser.",
                                Damaged => "A transferência anterior foi interrompida e a instalação ativa falhou na verificação. Use Reparar antes de jogar.",
                                Indeterminate => "A transferência anterior foi interrompida. Não consegui concluir a verificação; confira a pasta e as permissões.",
                            }
                        };
                        self.maintenance_status = status.into();
                        if self.prefs.offline { self.message = status.into(); }
                        if !found.activated_target && found.current == Damaged {
                            self.recovery = Some(status.into());
                            self.integrity_blocked = true;
                            if let Some(version) = &self.active
                                && let Err(e) = game_process::integrity::mark(&self.folder, version) {
                                // Do not erase the only durable evidence when the damage
                                // record cannot be persisted. Startup must inspect it again.
                                self.maintenance_status = format!("{status} Não consegui gravar o bloqueio: {e:#}");
                                return;
                            }
                        }
                        self.log_maintenance(found.checkpoint.operation,
                            if found.activated_target { Outcome::Succeeded } else { Outcome::Interrupted }, Some(&found.checkpoint.tag));
                        let _ = reliability::clear_transfer(&self.folder);
                    }
                    Ok(None) => {}
                    Err(_) => self.maintenance_status = "Não consegui ler o registro da última transferência. Use Verificar prontidão.".into(),
                }
            }
            Notification::HistoryDone(folder, summary) => {
                if self.folder == folder { self.maintenance_history = summary; }
            }
            Notification::MaintenanceCommitting => {
                self.maintenance_status = "Consolidando operação. Não feche o launcher.".into();
            }
            Notification::MaintProgress(message) => {
                if !self.maintenance_cancellable || self.transfer_phase.load(Ordering::Acquire) != TRANSFER_CANCELLED {
                    self.maintenance_status = message;
                }
            }
            Notification::MaintDone(op, result) => {
                self.busy = Busy::Idle;
                self.log_maintenance(op, if result.is_ok() { Outcome::Succeeded } else { Outcome::Failed }, None);
                self.maintenance_status = result.unwrap_or_else(|e| format!("Não concluído: {e:#}"));
            }
            Notification::Exported(result) => {
                self.busy = Busy::Idle;
                self.maintenance_cancellable = false;
                let cancelled = self.transfer_phase.load(Ordering::Acquire) == TRANSFER_CANCELLED;
                self.log_maintenance(Operation::Export, if cancelled { Outcome::Cancelled }
                    else if result.is_ok() { Outcome::Succeeded } else { Outcome::Failed }, None);
                self.maintenance_status = match result {
                    Ok((path, fingerprint)) => {
                        self.exported_fingerprint = fingerprint;
                        format!("Pacote exportado em {}. Leve o código por um canal confiável separado do arquivo.", path.display())
                    }
                    Err(e) => { self.exported_fingerprint.clear(); format!("Exportação não concluída: {e:#}") }
                };
            }
            Notification::Moved(result) => {
                self.busy = Busy::Idle;
                self.maintenance_cancellable = false;
                match result {
                    Ok((location, lock)) => {
                        if self.folder != location { self.invalidate_pc_inventory(); }
                        self.folder = location;
                        self.clear_launch_context();
                        self.launcher_lock = lock;
                        self.active = install::selected(&self.folder);
                        self.integrity_blocked = self.active.as_ref().is_some_and(|v|
                            game_process::integrity::blocked(&self.folder, v).unwrap_or(true));
                        self.disk_snapshot = None;
                        self.refresh_disk_now();
                        self.launcher_update = None;
                        self.profile_error = None;
                        self.process_verifying = false;
                        self.process_probe_notice = None;
                        self.game_external = false;
                        self.republished_asset = None;
                        self.advance_social_session();
                        self.log_maintenance(Operation::Move, Outcome::Succeeded, None);
                        self.maintenance_status = format!("O launcher agora usa {}. A pasta original ficou intacta.", self.folder.display());
                    }
                    Err(e) => {
                        self.log_maintenance(Operation::Move, if self.transfer_phase.load(Ordering::Acquire) == TRANSFER_CANCELLED
                            { Outcome::Cancelled } else { Outcome::Failed }, None);
                        self.maintenance_status = format!("Pasta original preservada: {e:#}");
                    }
                }
            }
            Notification::Readiness(check, warning, full) => {
                self.busy = Busy::Idle;
                if full.is_ok() { self.integrity_blocked = false; self.recovery = None; }
                else { self.integrity_blocked = self.active.as_ref().is_some_and(|version|
                    game_process::integrity::blocked(&self.folder, version).unwrap_or(true)); }
                self.missing_runtime = check.missing_runtime;
                let tag = self.active.as_ref().map(|v| v.tag.clone());
                self.log_maintenance(Operation::Verify, if check.ready && full.is_ok() { Outcome::Succeeded } else { Outcome::Failed }, tag.as_deref());
                self.maintenance_status = match warning {
                    Ok(Some(w)) => format!("{}  {}", check.message, w),
                    Ok(None) => check.message,
                    Err(e) => format!("{}  Não consegui verificar a versão dos saves: {e:#}", check.message),
                };
                match full {
                    Ok(()) => self.maintenance_status.push_str(if self.active.as_ref().is_some_and(|v| v.has_hash_inventory()) {
                        " Verificação completa SHA-256 concluída."
                    } else { " Verificação legada concluída; esta versão não tem inventário SHA-256." }),
                    Err(e) => self.maintenance_status = format!("Verificação completa não concluída: {e:#}. {}", self.maintenance_status),
                }
            }
            Notification::ExitDiagnosis(generation, folder, review)
                if self.folder == folder && self.launch_generation == generation && !self.game_running() =>
            {
                self.launch_reference = review.reference;
                let Some(hint) = review.message else { return };
                self.launch_diagnostic = Some(hint.clone());
                if self.busy != Busy::Downloading {
                    self.message = hint;
                }
            }
            Notification::PlayerLogOpened(generation, Err(e)) if self.launch_generation == generation => {
                self.toast(e.to_string(), true);
            }
            Notification::PlayerLogOpened(..) => {}
            Notification::ObservationDone(folder, Err(_)) if self.folder == folder => {
                self.maintenance_status = "Não consegui confirmar em qual release o save mudou.".into();
            }
            Notification::ExitDiagnosis(..) | Notification::ObservationDone(..) => {}
            Notification::LauncherCatalog { startup, result } => {
                self.launcher_update_busy = false;
                self.startup_updates.launcher(result.as_ref().ok().and_then(|offer| offer
                    .as_ref().map(|update| update.version.clone())));
                self.launcher_update_message = match result {
                    Ok(Some(offer)) => {
                        let label = format!("Launcher {} disponível.", offer.version);
                        if !startup && self.launcher_available.as_ref().map(|v| &v.version) != Some(&offer.version) {
                            self.toast(label.clone(), false);
                        }
                        self.launcher_available = Some(offer);
                        label
                    }
                    Ok(None) => {
                        self.launcher_available = None;
                        "Nenhuma atualização estável do launcher encontrada.".into()
                    }
                    Err(e) => format!("Não consegui consultar o launcher: {e:#}"),
                };
            }
            Notification::ShortcutCreated(result) => {
                if let Err(e) = result {
                    self.maintenance_status = format!("Não consegui criar o atalho: {e:#}");
                    self.toast("O jogo está instalado, mas o atalho não foi criado.", true);
                } else {
                    self.toast("Jogo instalado. Atalho disponível na área de trabalho.", false);
                }
            }
            Notification::OpenInstall(result) => {
                if let Err(e) = result {
                    self.maintenance_status = format!("Não consegui abrir a pasta: {e:#}");
                }
            }
            Notification::Uninstalled(result) => {
                self.busy = Busy::Idle;
                let version = self.active.as_ref().map(|v| v.tag.clone());
                self.log_maintenance(Operation::Uninstall,
                    if result.is_ok() { Outcome::Succeeded } else { Outcome::Failed }, version.as_deref());
                self.active = install::selected(&self.folder);
                self.integrity_blocked = self.active.as_ref().is_some_and(|v|
                    game_process::integrity::blocked(&self.folder, v).unwrap_or(true));
                self.disk_snapshot = None;
                self.refresh_disk_now();
                self.progress = 0.0;
                self.maintenance_status = match result {
                    Ok(Some(path)) => format!("Jogo desativado, saves preservados. Restaram arquivos em {}.", path.display()),
                    Ok(None) => "Jogo desinstalado. Saves e configurações preservados.".into(),
                    Err(e) => format!("Não desinstalei o jogo: {e:#}"),
                };
                self.message = self.maintenance_status.clone();
                self.recovery = None;
                if self.active.is_none() { self.clear_launch_context(); }
                self.rollback_until = None;
            }
            Notification::LauncherUpdate(result) => {
                self.launcher_update_busy = false;
                self.launcher_update_message = match result {
                    Ok(update) => {
                        let msg = format!("Versão {} pronta. Reinicie para aplicar.", update.version);
                        self.launcher_update = Some(update);
                        msg
                    }
                    Err(e) => {
                        self.launcher_available = None;
                        format!("Atualização não aplicada: {e:#}. Busque outra vez para confirmar o pacote.")
                    }

                };
            }
            Notification::HdPackDone(result) => {
                let cancelled = self.transfer_phase.load(Ordering::Acquire) == TRANSFER_CANCELLED;
                self.hd_pack_working = false;
                self.busy = Busy::Idle;
                self.progress = 0.0;
                self.hd_pack_status = match result {
                    Ok(()) => "Pacote HD instalado. Em uma build compatível, ative em Gráficos → Ajustes avançados.".into(),
                    Err(_) if cancelled => "Download cancelado. O jogo e o pacote anterior foram preservados.".into(),
                    Err(e) => format!("Não consegui instalar o Pacote HD: {e:#}. Tente novamente."),
                };
                self.message = self.hd_pack_status.clone();
                self.toast(if cancelled { "Pacote HD cancelado" } else if self.hd_pack_status.starts_with("Pacote HD instalado") {
                    "Pacote HD instalado"
                } else { "Falha no Pacote HD" }, !cancelled && self.hd_pack_status.starts_with("Não consegui"));
            }
            Notification::DeviceDownloadResolved(generation, device, result) => {
                if !self.device_request_current(generation) {
                    return;
                }
                match result {
                    Ok(download) => {
                        self.device_download_status = format!("Abrindo {} no navegador…", device.label());
                        let tx = tx.clone();
                        std::thread::spawn(move || {
                            let result = open_browser_link(download.url.as_str());
                            let _ = tx.send(Notification::DeviceDownloadOpened(generation, device, download, result));
                        });
                    }
                    Err(error) => {
                        self.device_download_busy = false;
                        self.device_download_status = format!("{}: {error:#} Use Ver versões oficiais para conferir.", device.label());
                    }
                }
            }
            Notification::DeviceDownloadOpened(generation, device, download, result) => {
                if !self.device_request_current(generation) {
                    return;
                }
                self.device_download_busy = false;
                self.device_download_status = match result {
                    Ok(()) => download.browser_message(device),
                    Err(error) => format!("Encontrei {} ({}), mas não consegui abrir o navegador: {error:#}. Use Ver versões oficiais.",
                        download.filename, download.tag),
                };
            }
            Notification::DeviceCatalogOpened(generation, result) => {
                if !self.device_request_current(generation) { return; }
                self.device_download_busy = false;
                self.device_download_status = match result {
                    Ok(()) => "Catálogo oficial enviado ao navegador.".into(),
                    Err(error) => format!("Não consegui abrir o navegador: {error:#}. Endereço: https://github.com/{}/releases", release::REPO),
                };
            }
            Notification::BrowserOpened { report, result } => match (report, result) {
                (true, result) => self.report_browser_message = Some(match result {
                    Ok(()) => "Link entregue ao navegador. Nada foi enviado.".into(),
                    Err(e) => format!("Não consegui abrir o GitHub: {e:#}."),
                }),
                (false, Err(e)) => self.message = format!("Não consegui abrir o navegador: {e:#}."),
                (false, Ok(())) => {},
            },
            Notification::SocialAction(epoch, result) => {
                if epoch != self.friends_epoch { return; }
                self.friends_loading = false;
                self.friends_cancel = None;
                let failed = result.is_err();
                self.friends_status = match result {
                    Ok(text) => text.to_string(),
                    Err(e) => e.to_string(),
                };
                self.toast(self.friends_status.clone(), failed);
                // Never resend after a timeout. Get fresh state before enabling another action.
                self.friends_stale = true;
                self.friends_revision = self.friends_revision.wrapping_add(1);
                self.next_friends_refresh = Instant::now() + Duration::from_secs(1);
            }
            Notification::Friends(epoch, result) => {
                if epoch != self.friends_epoch {
                    return;
                }
                self.friends_revision = self.friends_revision.wrapping_add(1);
                self.friends_loading = false;
                self.friends_helper = false;
                self.friends_cancel = None;
                match result {
                    Ok(snapshot) => {
                        let ttl = snapshot.live_ttl(costa_livre_launcher::invite_link::utc());
                        self.friends_live_until = ttl.map(|ttl| Instant::now() + ttl);
                        self.friends_stale = ttl.is_some_and(|ttl| ttl.is_zero());
                        if snapshot.live && !self.friends_stale {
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
                        if snapshot.presence().is_some_and(|p| p.1) {
                            self.next_friends_refresh = Instant::now() + Duration::from_secs(8);
                        }
                        self.friends = Some(snapshot);
                    }
                    Err(e) => {
                        self.friends_stale = true;
                        self.friends_live_until = None;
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
            Notification::Launched(result) => {
                self.launch_pending = false;
                match result {
                    Ok(((child, measurement), observation, channel)) => {
                        self.measurement = Some(measurement);
                        self.social_channel = channel;
                        if !self.close_pending && self.prefs.appearance.action_sounds {
                            launcher_sound::play(launcher_sound::Cue::Game,
                                self.prefs.appearance.sound_volume, self.prefs.appearance.night_silence);
                        }
                        self.save_observation = observation;
                        let record = self.active.as_ref().context("versão não selecionada")
                            .and_then(|version| install::executable_path(&self.folder, version))
                            .and_then(|exe| game_process::record(&self.folder, child.id(), &exe));
                        self.child = Some(child);
                        self.refresh_disk_now();
                        self.launched_at = Some(Instant::now());
                        self.startup_noted = false;
                        self.recovery = None;
                        self.advance_social_session();
                        if self.busy != Busy::Downloading {
                            self.message = match record {
                                Ok(()) => "Iniciando o jogo…".into(),
                                Err(e) => format!(
                                    "Processo iniciado. Mantenha o launcher aberto: não consegui salvar o rastreio ({e:#})."
                                ),
                            };
                        }
                    }
                    Err(err) => {
                        self.launch_reference = None;
                        if let Some(warning) = err.downcast_ref::<OlderSave>() {
                            if let Some(v) = &self.active {
                                self.allow_older_once = Some((v.directory.clone(), Instant::now() + Duration::from_secs(20)));
                            }
                            self.maintenance_status = warning.0.clone();
                            self.message = format!("{} Clique em Jogar novamente em até 20 s para confirmar.", warning.0);
                            return;
                        }
                        self.report_stage = reports::Stage::Start;
                        self.launch_diagnostic = Some(format!("Não foi possível iniciar o jogo: {err:#}"));
                        if let Some(runtime) = err.downcast_ref::<compat::MissingRuntime>() {
                            self.missing_runtime = Some(*runtime);
                            self.recovery = None;
                            if self.busy != Busy::Downloading {
                                self.message = runtime.to_string();
                            }
                            return;
                        }
                        let tag = self.active.as_ref().map_or("o jogo", |v| v.tag.as_str());
                        self.recovery = Some(format!("Não consegui abrir {tag}: {err:#}"));
                        if self.busy != Busy::Downloading {
                            self.message = self.recovery.clone().unwrap_or_default();
                        }
                    }
                }
            }
            Notification::Progress(p, s) => {
                self.progress = p;
                if !self.cancel.load(Ordering::Relaxed) {
                    self.message = s;
                }
            }
            Notification::Checked { beta, result } => {
                self.busy = Busy::Idle;
                let stale = std::mem::take(&mut self.catalog_request_invalidated);
                if self.prefs.offline { return; }
                if stale || beta != self.prefs.beta {
                    let now = Instant::now();
                    if let Err(error) = result
                        && let Some(wait) = release::rate_limit_wait(&error)
                    {
                        self.rate_limited_until = Some(now + wait);
                    }
                    self.next_check = self.rate_limited_until.filter(|until| *until > now).unwrap_or(now);
                    return;
                }
                self.release_diagnostic = None;
                if result.is_ok() {
                    self.release_failures = 0;
                    self.rate_limited_until = None;
                    self.last_catalog = Some(Instant::now());
                    self.blocked_newer = None;
                    self.remote = None;
                    self.radar = None;
                }
                use ReleaseAvailability::*;
                let diagnostic = match result {
                    Ok(Available(data)) => {
                        self.available_beta = data.prerelease;
                        let candidate = data.candidate;
                        if self.install_retry_asset != Some(candidate.asset_id) {
                            self.install_retry_count = 0;
                            self.install_retry_at = Instant::now();
                            self.install_retry_asset = Some(candidate.asset_id);
                        }
                        self.radar = Some(data.radar);
                        let republished = self.active.as_ref().is_some_and(|v| reliability::is_republished(v, &candidate));
                        let fingerprint = (candidate.asset_id, candidate.sha256.clone());
                        if republished && self.republished_asset.as_ref() != Some(&fingerprint) {
                            self.republished_asset = Some(fingerprint);
                            self.log_maintenance(Operation::Republished, Outcome::Detected, Some(&candidate.tag));
                        }
                        self.remote = Some(candidate);
                        self.blocked_newer = data.blocked_newer;
                        self.message = if republished {
                            "A release atual foi republicada com outro pacote. Confira antes de atualizar.".into()
                        } else if let Some(problem) = &self.blocked_newer {
                            format!("{problem}. O pacote estável anterior pode ser selecionado manualmente.")
                        } else if self.newer() && self.paused_offer() {
                            "Download pausado. Selecione Retomar para continuar.".into()
                        } else if self.newer() && self.switching_to_native_linux() {
                            "A edição Linux nativa está disponível. Se instalar, a versão Wine/Proton e os saves dela ficam guardados.".into()
                        } else if self.newer() {
                            format!("{} está disponível.", self.remote.as_ref().unwrap().tag)
                        } else {
                            "A versão instalada já é a mais recente deste canal.".into()
                        };
                        None
                    }
                    Ok(NoPublishedRelease) => Some(ReleaseDiagnostic::NoPublishedRelease),
                    Ok(BetaDisabled {
                        release,
                        has_compatible_package,
                    }) => Some(ReleaseDiagnostic::BetaDisabled(
                        release,
                        has_compatible_package,
                    )),
                    Ok(NoCompatiblePackage { release }) => {
                        Some(ReleaseDiagnostic::NoCompatiblePackage(release))
                    }
                    Err(err) => {
                        self.report_stage = reports::Stage::Check;
                        self.release_failures = self.release_failures.saturating_add(1);
                        let now = Instant::now();
                        let retry = Duration::from_secs((15u64 << (self.release_failures - 1).min(6)).min(600));
                        let limited = release::rate_limit_wait(&err);
                        self.rate_limited_until = limited.map(|wait| now + wait);
                        self.next_check = now + limited.unwrap_or(retry);
                        let retained = self.last_catalog.is_some_and(|at| at.elapsed() <= Duration::from_secs(30 * 60))
                            && self.remote.is_some();
                        if !retained {
                            self.remote = None;
                            self.radar = None;
                            self.blocked_newer = None;
                        }
                        Some(ReleaseDiagnostic::CheckFailed(if retained {
                            format!("catálogo anterior desatualizado; confirme online antes de instalar. {err:#}")
                        } else {
                            format!("{err:#}")
                        }))
                    }
                };
                if let Some(d) = &diagnostic {
                    self.message = d.detail(self.platform);
                }
                self.release_diagnostic = diagnostic;
                let game_offer = self.remote.as_ref().filter(|candidate| self.active.as_ref()
                    .is_some_and(|installed| !reliability::is_republished(installed, candidate))
                    && self.newer() && !self.paused_offer() && self.blocked_newer.is_none()
                    && self.release_diagnostic.is_none())
                    .map(|candidate| candidate.asset_id);
                self.startup_updates.game(game_offer);
            }
            Notification::Prepared(result) => match result {
                Ok(prepared) => {
                    self.prepared = Some(prepared);
                    self.next_activation_probe = Instant::now();
                    self.message = if self.game_running() {
                        "Pacote verificado. Feche o jogo para aplicar a atualização.".into()
                    } else {
                        "Pacote verificado. Preparando ativação…".into()
                    };
                }
                Err(err) => {
                    self.shortcut_after_install = false;
                    self.finish_install(Err(err));
                },
            },
            Notification::InviteTest(result) => {
                self.invite_test_pending = false;
                self.invite_test_status = match result {
                    Ok(()) => "O sistema aceitou o teste. Confira a central de notificações.".into(),
                    Err(e) => format!("Não consegui enviar o teste de convite: {e:#}"),
                };
            }
            Notification::Activated(result) => {
                let shortcut = std::mem::take(&mut self.shortcut_after_install);
                if shortcut && result.is_ok() {
                    let tx = tx.clone();
                    std::thread::spawn(move || {
                        let _ = tx.send(Notification::ShortcutCreated(distribution::create_desktop_shortcut()));
                    });
                }
                self.finish_install(result);
            },
            Notification::InstallCommitting => self.message =
                "Consolidando a instalação verificada. Esta etapa não pode ser cancelada.".into(),
            Notification::RollbackReady(result) => {
                let (old, backup, lease) = match result {
                    Ok(ready) => ready,
                    Err(e) => {
                        self.busy = Busy::Idle;
                        self.report_stage = reports::Stage::Restore;
                        self.message = format!("Restauração não aplicada: {e:#}.");
                        return;
                    }
                };
                let mut proposed = self.prefs.clone();
                proposed.auto = false;
                if let Err(e) = write_preferences(&self.folder, &proposed) {
                    self.busy = Busy::Idle;
                    self.report_stage = reports::Stage::Restore;
                    self.message = format!("Restauração não aplicada: não consegui pausar o auto-update ({e:#}).");
                    return;
                }
                self.prefs = proposed;
                self.message = "Aplicando a versão anterior que passou na verificação…".into();
                let folder = self.folder.clone();
                let lock = Arc::clone(&self.launcher_lock);
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let (_lease, _lock) = (lease, lock);
                    let result = _lease.check().and_then(|()| install::activate_validated_previous(&folder, &old))
                        .map(|()| (old, backup));
                    let _ = tx.send(Notification::Restored(result));
                });
            }
            Notification::Restored(result) => {
                self.busy = Busy::Idle;
                let tag = result.as_ref().ok().map(|(v,_)| v.tag.clone());
                self.log_maintenance(Operation::Rollback, if result.is_ok() { Outcome::Succeeded } else { Outcome::Failed }, tag.as_deref());
                match result {
                    Ok((v, backup)) => {
                        self.auto_declined = self.remote.as_ref().map(|r| r.asset_id);
                        self.message =
                            format!("Versão {} restaurada. Update automático pausado.", v.tag);
                        if let Some(backup) = backup {
                            self.message.push_str(&format!(
                                " Backup dos saves locais conhecidos: {}.{}",
                                backup.path.display(), backup.warning()
                            ));
                        }
                        self.disk_snapshot = None;
                        self.refresh_disk_now();
                        self.active = Some(v);
                        self.integrity_blocked = self.active.as_ref().is_some_and(|v|
                            game_process::integrity::blocked(&self.folder, v).unwrap_or(true));
                        self.recovery = None;
                        self.clear_launch_context();
                        self.toast = None;
                    }
                    Err(e) => {
                        self.report_stage = reports::Stage::Restore;
                        self.message = format!(
                            "Não consegui restaurar a instalação: {e:#}. Update automático pausado."
                        );
                    }
                }
            }
        }
    }

    fn finish_install(&mut self, result: Result<Installed>) {
        let catalog_download = matches!(&self.active_transfer, Some((Operation::Install | Operation::Update, _)));
        let transfer_key = self.transfer_key.take();
        let paused = catalog_download && transfer_key.is_some()
            && self.transfer_phase.load(Ordering::Acquire) == TRANSFER_PAUSED;
        if let Some((op, tag)) = self.active_transfer.take() {
            let outcome = if result.is_ok() { Outcome::Succeeded }
                else if paused { Outcome::Interrupted }
                else if self.transfer_phase.load(Ordering::Acquire) == TRANSFER_CANCELLED { Outcome::Cancelled }
                else { Outcome::Failed };
            let _ = reliability::clear_transfer(&self.folder);
            let tag = if tag.is_empty() { result.as_ref().ok().map(|v| v.tag.as_str()) } else { Some(tag.as_str()) };
            if op == Operation::Import {
                self.maintenance_status = match &result {
                    Ok(v) => format!("A versão {} foi importada e verificada.", v.tag),
                    Err(e) if e.is::<ReviewPending>() => e.to_string(),
                    Err(e) => format!("Importação não realizada: {e:#}"),
                };
            }
            self.log_maintenance(op, outcome, tag);
        }
        self.busy = Busy::Idle;
        match result {
            Ok(active) => {
                if std::mem::take(&mut self.install_checked_intact) {
                    self.message = format!("{} verificada. Nenhum arquivo precisou ser baixado.", active.tag);
                    self.toast("Arquivos íntegros. Nenhum download necessário.", false);
                } else {
                    self.message = format!("{} instalada e verificada.", active.tag);
                    self.toast("Instalação concluída. Arquivos verificados.", false);
                    if !self.close_pending && self.prefs.appearance.action_sounds {
                        launcher_sound::play(launcher_sound::Cue::Installed,
                            self.prefs.appearance.sound_volume, self.prefs.appearance.night_silence);
                    }
                }
                let same = active_identity(self.active.as_ref()) == active_identity(Some(&active));
                let has_previous = self.disk_snapshot.as_ref().is_some_and(|disk| disk.has_previous)
                    || self.active.as_ref().is_some_and(|old| old.asset_id != active.asset_id
                        && (old.tag != active.tag || install::platform_for_executable(&old.executable)
                            != install::platform_for_executable(&active.executable)));
                self.disk_snapshot = Some(DisplayDisk {
                    active: active_identity(Some(&active)),
                    valid: true, // The activation worker just verified this payload.
                    runner: self.disk_snapshot.as_ref().filter(|_| same).and_then(|disk| disk.runner),
                    missing_runtime: self.disk_snapshot.as_ref().filter(|_| same).and_then(|disk| disk.missing_runtime),
                    alternate: self.disk_snapshot.as_ref().filter(|_| same).and_then(|disk| disk.alternate),
                    has_previous,
                });
                self.active = Some(active);
                self.integrity_blocked = self.active.as_ref().is_some_and(|v|
                    game_process::integrity::blocked(&self.folder, v).unwrap_or(true));
                self.refresh_disk_now();
                self.republished_asset = None;
                self.clear_launch_context();
                self.recovery = None;
                self.install_retry_count = 0;
                self.progress = 1.0;
            }
            Err(err) => {
                if let Some(pending) = err.downcast_ref::<ReviewPending>() {
                    self.active = Some(pending.0.clone());
                    self.clear_launch_context();
                    self.auto_declined = Some(pending.0.asset_id);
                    self.disk_snapshot = None;
                    self.refresh_disk_now();
                    self.integrity_blocked = true;
                    self.install_checked_intact = false;
                    self.report_stage = reports::Stage::Install;
                    self.progress = 0.0;
                    self.message = pending.to_string();
                    self.toast("Versão aplicada. Verificação pendente.", true);
                    return;
                }
                if paused {
                    // The worker has already closed the HTTP response and flushed
                    // the partial. Never promise a byte count before that point.
                    self.prefs.paused_download = transfer_key;
                    let saved = write_preferences(&self.folder, &self.prefs).is_ok();
                    let notice = if saved {
                        "Download pausado. Selecione Retomar para continuar."
                    } else {
                        "Pausado nesta sessão. Não consegui salvar a pausa para a próxima abertura."
                    };
                    self.message = notice.into();
                    self.toast(notice, !saved);
                    self.progress = 0.0;
                    return;
                }
                let cancelled = self.transfer_phase.load(Ordering::Acquire) == TRANSFER_CANCELLED;
                if !cancelled {
                    self.report_stage = reports::Stage::Install;
                    if let Some(wait) = release::rate_limit_wait(&err) {
                        let until = Instant::now() + wait;
                        self.rate_limited_until = Some(self.rate_limited_until.map_or(until, |old| old.max(until)));
                        self.next_check = self.next_check.max(until);
                    }
                }
                self.message = if cancelled {
                    "Download cancelado.".into()
                } else {
                    format!("Instalação não aplicada. {}", reliability::diagnose_transfer(&err).message())
                };
                if self.active.is_some() {
                    self.message.push_str(" A versão instalada foi preservada.");
                }
                self.toast(if cancelled { "Download cancelado." } else { "Não foi possível concluir a instalação." }, !cancelled);
                self.progress = 0.0;
                if !catalog_download { return; }
                if cancelled || !reliability::diagnose_transfer(&err).retry_unattended() {
                    self.auto_declined = self.remote.as_ref().map(|r| r.asset_id);
                } else {
                    self.install_retry_count = self.install_retry_count.saturating_add(1);
                    self.install_retry_at = Instant::now()
                        + Duration::from_secs(120 * u64::from(self.install_retry_count.min(5)));
                }
            }
        }
    }

    fn finish_game_exit(
        &mut self, status: std::process::ExitStatus, early: bool, tx: &mpsc::Sender<Notification>,
    ) {
        if let Some(message) = launcher_health::launch_exit_message(status, early) {
            self.report_stage = reports::Stage::Start;
            self.launch_diagnostic = Some(message.clone());
            if self.busy != Busy::Downloading {
                self.message = message;
            }
            if let Some((exe, started)) = self.launch_reference.take() {
                let folder = self.folder.clone();
                let generation = self.launch_generation;
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let hint = launcher_health::inspect_exit(&folder, &exe, status, started, early);
                    let _ = tx.send(Notification::ExitDiagnosis(generation, folder, hint));
                });
            }
        } else {
            self.launch_diagnostic = None;
            self.launch_reference = None;
            if self.busy != Busy::Downloading {
                self.message = "Jogo fechado.".into();
            }
        }
    }

    fn tick(&mut self, tx: &mpsc::Sender<Notification>) -> bool {
        if self.startup_updates.settle(Instant::now()) { return true; }
        let seconds = remaining_wait(self.rate_limited_until, Instant::now());
        if self.cooldown_seconds != seconds {
            self.cooldown_seconds = seconds;
            if seconds == 0 { self.rate_limited_until = None; }
            return true;
        }
        if self.friends_live_until.is_some_and(|until| Instant::now() >= until) {
            self.friends_live_until = None;
            self.friends_stale = true;
            self.friends_revision = self.friends_revision.wrapping_add(1);
            self.friends_status = "A presença anterior expirou. Sincronize para atualizar.".into();
            return true;
        }
        if self.toast.as_ref().is_some_and(|(_, _, until)| Instant::now() >= *until) {
            self.toast = None;
            return true;
        }
        let child_status = self.child.as_mut().map(Child::try_wait).transpose();
        let exit_status = match child_status {
            Ok(status) => status.flatten(),
            Err(e) => {
                // Retire the failed handle; the independent profile/identity
                // probe will confirm whether the game is still alive.
                self.child.take();
                self.launched_at = None;
                self.process_verifying = true;
                self.launch_diagnostic = Some("Não foi possível acompanhar a janela. Você pode consultar o log desta tentativa.".into());
                self.refresh_disk_now();
                self.process_probe_notice = Some(format!("O acompanhamento do processo falhou ({e})."));
                self.recovery = Some("Não consegui acompanhar o processo do jogo. Verificando o perfil…".into());
                if self.busy != Busy::Downloading {
                    self.message = self.recovery.clone().unwrap_or_default();
                }
                return true;
            }
        };
        let game_closed = exit_status.is_some();
        if let Some(status) = exit_status {
            self.compat_exit_first_idle = false;
            let early = self.launched_at.take().is_some_and(|t| t.elapsed() < launcher_health::STARTUP_GRACE);
            if let Some(child) = self.child.take() {
                game_process::clear(&self.folder, child.id());
            }
            self.pending_exit = Some((status, early));
            self.process_verifying = true;
            self.refresh_disk_now();
            self.advance_social_session();
            if self.busy != Busy::Downloading {
                self.message = "O processo inicial encerrou. Verificando o perfil do jogo…".into();
            }
        } else if !self.startup_noted
            && self.launched_at.is_some_and(|at| at.elapsed() >= launcher_health::STARTUP_GRACE)
            && self.child.is_some()
        {
            self.startup_noted = true;
            let mut message = "O processo ainda está rodando, mas o launcher não consegue ver se a janela apareceu. Se não abriu, consulte o log.".to_owned();
            if self.launch_reference.as_ref().is_some_and(|(exe, _)| compat::uses_compat(exe)) {
                message.push_str(" Encerre a tentativa pelo gerenciador de tarefas antes de testar outro runtime.");
            }
            self.launch_diagnostic = Some(message);
            if self.busy != Busy::Downloading {
                self.message = "Processo em execução · janela não confirmada.".into();
            }
            return true;
        }
        if !self.game_running() && !self.launch_pending
            && let Some(observation) = self.save_observation.take()
        {
            let folder = self.folder.clone();
            let lock = self.launcher_lock.clone();
            let tx = tx.clone();
            std::thread::spawn(move || {
                let _lock = lock;
                let result = observation.finish(&folder);
                let _ = tx.send(Notification::ObservationDone(folder, result.map(|_| ())));
            });
        }
        if self.prepared.is_some() {
            if self.cancel.load(Ordering::Relaxed) {
                let staged = self.prepared.take();
                let tx = tx.clone();
                std::thread::spawn(move || {
                    drop(staged);
                    let _ = tx.send(Notification::Activated(Err(anyhow::anyhow!(
                        "cancelado antes da ativação"
                    ))));
                });
                return true;
            }
            if !self.friends_helper && !self.launch_pending && !self.game_running()
                && Instant::now() >= self.next_activation_probe
            {
                self.next_activation_probe = Instant::now() + Duration::from_millis(500);
                self.refresh_disk_now(); // Ignore a probe racing the activation worker’s own lease.
                let prepared = self.prepared.take().expect("verificado acima");
                let folder = self.folder.clone();
                let cancel = self.cancel.clone();
                let phase = Arc::clone(&self.transfer_phase);
                let launcher_lock = Arc::clone(&self.launcher_lock);
                let tx = tx.clone();
                self.message = "Aplicando os arquivos verificados…".into();
                std::thread::spawn(move || {
                    let lease = match probe_game_profile(&folder) {
                        Ok(true) => {
                            let _ = tx.send(Notification::ActivationDeferred(prepared));
                            return;
                        }
                        Ok(false) => {
                            let profile = game_process::profile::lease_for_activation(
                                &folder, prepared.compat_target(), None
                            ).or_else(|error| {
                                if !game_process::profile::windows_helper_required(&error) || !prepared.compat_target() {
                                    return Err(error);
                                }
                                let executable = prepared.verified_compat_helper(&folder, &cancel)?;
                                game_process::profile::lease_for_activation(&folder, true, Some(&executable))
                            });
                            match profile {
                                Err(error) if game_process::profile::waiting_for_windows_profile(&error)
                                    || game_process::profile::probe(&folder).is_ok_and(|busy| busy) =>
                                {
                                    let _ = tx.send(Notification::ActivationDeferred(prepared));
                                    return;
                                }
                                result => result,
                            }
                        },
                        Err(e) => Err(e),
                    };
                    let result = match lease {
                        Ok(profile) => {
                            let activated = prepared.activate_with_commit_and_retention(&folder, &cancel, || {
                                if profile.check().is_err() || !claim_transfer(&phase, TRANSFER_COMMITTING) {
                                    return false;
                                }
                                let _ = tx.send(Notification::InstallCommitting);
                                true
                            }, &launcher_lock, profile.library());
                            activated.and_then(|version| review_committed(&folder, version, || profile.check()))
                        },
                        Err(e) => {
                            drop(prepared);
                            Err(e.context(
                                "não consegui liberar acesso ao perfil para aplicar o pacote",
                            ))
                        }
                    };
                    let _ = tx.send(Notification::Activated(result));
                });
                return true;
            }
        }
        if self
            .rollback_until
            .is_some_and(|(_, until)| Instant::now() >= until)
        {
            self.rollback_until = None;
            if self.busy == Busy::Idle {
                self.message = "A confirmação expirou. Nenhuma versão foi trocada.".into();
            }
            return true;
        }
        if !self.prefs.offline && self.install_offer.is_none() && !self.recovery_pending
            && !(self.prefs.appearance.light_launcher && self.game_running())
            && self.busy == Busy::Idle && Instant::now() >= self.next_check {
            self.check(tx.clone());
            return true;
        }
        if self.prefs.auto && self.install_offer.is_none() && !self.active.as_ref().is_some_and(|v| v.published.is_empty()
            || self.remote.as_ref().is_some_and(|r| reliability::is_republished(v, r)))
            && !self.switching_to_native_linux()
            && self.active.is_some()
            && !matches!(self.release_diagnostic, Some(ReleaseDiagnostic::CheckFailed(_)))
            && self.blocked_newer.is_none()
            && self.newer() && !self.paused_offer()
            && self.busy == Busy::Idle
            && self.profile_error.is_none()
            && (!self.game_running() || self.prefs.background_downloads)
            && !self.friends_helper
            && self.install_retry_count < 3
            && Instant::now() >= self.install_retry_at
            && self
                .remote
                .as_ref()
                .is_some_and(|r| Some(r.asset_id) != self.auto_declined
                    && !self.startup_updates.holds_game(r.asset_id))
        {
            self.start_install(tx.clone());
            return self.busy == Busy::Downloading || game_closed;
        }
        game_closed
    }
}

fn read_preferences(path: &Path) -> (Preferences, Option<String>) {
    use std::io::Read;
    let load = || -> Result<Option<Preferences>> {
        const LIMIT: u64 = 64 * 1024;
        let file = match fs::File::open(path.join("preferences.json")) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let mut data = Vec::new();
        file.take(LIMIT + 1).read_to_end(&mut data)?;
        anyhow::ensure!(data.len() as u64 <= LIMIT, "arquivo de preferências grande demais");
        Ok(Some(serde_json::from_slice(&data)?))
    };
    match load() {
        Ok(prefs) => (prefs.unwrap_or_default(), None),
        Err(error) => (Preferences { offline: true, ..Preferences::default() },
            Some(format!("Não consegui ler suas preferências. Mantive o launcher offline: {error:#}"))),
    }
}

fn write_preferences(path: &Path, prefs: &Preferences) -> Result<()> {
    let file = tempfile::NamedTempFile::new_in(path)?;
    serde_json::to_writer(file.as_file(), prefs)?;
    file.as_file().sync_all()?;
    file.persist(path.join("preferences.json"))?;
    Ok(())
}

fn sync_preferences_controls(ui: &Launcher, persisted: &Preferences) {
    ui.set_beta(persisted.beta);
    set_appearance(ui, &persisted.appearance);
    ui.set_auto_update(persisted.auto);
    ui.set_invite_notifications(persisted.invite_notifications);
    ui.set_low_profile(persisted.low_profile);
    ui.set_game_quality(persisted.game_quality.clamp(0, 3));
    ui.set_reduce_motion(persisted.reduce_motion);
    ui.set_background_downloads(persisted.background_downloads);
    ui.set_download_rate(persisted.download_rate.min(10240) as i32);
}

// Slint uses logical pixels. Keep room for the desktop panel and window frame
// when returning from the borderless couch or mini view on a small display.
fn fit_launcher_size(
    desired: (f64, f64), monitor: Option<(f64, f64)>, mini: bool,
) -> (f64, f64) {
    let (min_width, min_height) = if mini { (420.0, 290.0) } else { (590.0, 520.0) };
    let (width, height) = monitor.unwrap_or((f64::INFINITY, f64::INFINITY));
    (
        desired.0.min((width - 32.0).floor()).max(min_width),
        desired.1.min((height - 88.0).floor()).max(min_height),
    )
}

fn size_for_monitor(
    window: &slint::winit_030::winit::window::Window, desired: (f64, f64), mini: bool,
) -> (f64, f64) {
    let screen = window.current_monitor().map(|monitor| {
        let size = monitor.size().to_logical::<f64>(monitor.scale_factor());
        (size.width, size.height)
    });
    fit_launcher_size(desired, screen, mini)
}

fn bind(ui: &Launcher, state: &Rc<RefCell<Model>>, tx: &mpsc::Sender<Notification>) {
    {
        let state = Rc::clone(state);
        let weak = ui.as_weak();
        let tx = tx.clone();
        ui.on_run_pc_check(move |video| {
            let mut model = state.borrow_mut();
            model.start_pc_check(video, tx.clone());
            if let Some(w) = weak.upgrade() { model.paint(&w); }
        });
    }

    {
        let state = Rc::clone(state);
        let weak = ui.as_weak();
        let tx = tx.clone();
        ui.on_export_pc_report(move || {
            let mut model = state.borrow_mut();
            if !model.pc_check_ready || model.pc_check_job.is_some() || model.pc_export_busy { return; }
            let report = model.pc_check_summary.split_once("\n\nRuntime:")
                .map_or(model.pc_check_summary.as_str(), |(summary, _)| summary)
                .to_owned();
            let video = model.pc_check_video.split_once(": ").map_or("", |(_, result)| result);
            let video = if video.starts_with("a janela apresentou um quadro D3D11.") { video.to_owned() } else { String::new() };
            let directory = model.anchor.join("Diagnosticos");
            let events = tx.clone();
            model.pc_export_busy = true;
            model.pc_export_status = "Salvando relatório…".into();
            std::thread::spawn(move || {
                let _ = events.send(Notification::PcReportExported(
                    costa_livre_launcher::pc_check::export_report(&directory, &report, &video)
                ));
            });
            if let Some(w) = weak.upgrade() { model.paint(&w); }
        });
    }

    {
        let weak = ui.as_weak();
        ui.on_preview_startup_sound(move || {
            if let Some(w) = weak.upgrade() {
                launcher_sound::play(launcher_sound::Cue::Startup,
                    w.get_sound_volume().clamp(0, 100) as u8, w.get_night_silence());
            }
        });
        let weak = ui.as_weak();
        ui.on_preview_action_sound(move |installed| {
            if let Some(w) = weak.upgrade() {
                let cue = if installed { launcher_sound::Cue::Installed } else { launcher_sound::Cue::Game };
                launcher_sound::play(cue, w.get_sound_volume().clamp(0, 100) as u8, w.get_night_silence());
            }
        });
    }
    {
        let weak = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_load_quality_previews(move || {
            let Some(w) = weak.upgrade() else { return; };
            m.borrow_mut().request_quality_previews(&w, &tx);
        });
    }
    {
        use slint::winit_030::winit::{dpi::LogicalSize, window::Fullscreen};
        let weak = ui.as_weak();
        let previous = Cell::new(0);
        let desktop_size = Cell::new((1120.0, 670.0));
        ui.on_mode_changed(move || {
            if let Some(w) = weak.upgrade() {
                let mode = w.get_launcher_mode();
                let from = previous.replace(mode);
                if from == mode { return; }
                let _ = w.window().with_winit_window(|window| {
                    if from == 0 && !window.is_maximized() {
                        let size = window.inner_size().to_logical::<f64>(window.scale_factor());
                        if size.width >= 590.0 && size.height >= 520.0 {
                            desktop_size.set((size.width, size.height));
                        }
                    }
                    if mode == 2 {
                        window.set_fullscreen(Some(Fullscreen::Borderless(None)));
                    } else {
                        window.set_fullscreen(None);
                        let desired = if mode == 1 { (478.0, 330.0) } else { desktop_size.get() };
                        let (width, height) = size_for_monitor(window, desired, mode == 1);
                        let _ = window.request_inner_size(LogicalSize::new(width, height));
                    }
                });
            }
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        let tx = tx.clone();
        ui.on_toggle_offline(move || {
            if let Some(w) = weak.upgrade() {
                let mut m = state.borrow_mut();
                if !matches!(m.busy, Busy::Idle | Busy::Checking) || m.launcher_update_busy { return; }
                let mut next = m.prefs.clone();
                next.offline = !next.offline;
                match write_preferences(&m.folder, &next) {
                    Err(e) => m.maintenance_status = format!("Não consegui salvar o modo offline: {e:#}"),
                    Ok(()) => {
                        m.prefs = next;
                        m.invalidate_pc_inventory();
                        if m.prefs.offline {
                            // The game catalog has at most one in-flight query. Do
                            // not accept its output if the user returns online
                            // before it completes.
                            m.catalog_request_invalidated |= m.busy == Busy::Checking;
                            m.startup_updates.dismiss();
                            // Descarta a busca anterior mesmo se o modo online voltar antes da resposta.
                            m.device_download_generation = m.device_download_generation.wrapping_add(1);
                            m.device_download_busy = false;
                            m.device_download_status.clear();
                            m.advance_social_session();
                            m.friends_status = "Modo offline. A lista só sincroniza quando voltar online.".into();
                            m.remote = None;
                            m.radar = None;
                            m.launcher_available = None;
                            m.launcher_update_message = "Modo offline: consulta do launcher pausada.".into();
                            m.last_catalog = None;
                            m.release_diagnostic = None;
                            m.maintenance_status = "Modo offline ativado. Downloads e sincronização estão pausados.".into();
                            m.message = offline_status(m.active.is_some()).into();
                        } else {
                            m.next_check = Instant::now();
                            m.maintenance_status = "Modo online ativado.".into();
                            m.check(tx.clone());
                            m.check_launcher_catalog(tx.clone());
                        }
                    }
                }
                m.paint(&w);
            }
        });
    }
    {
        let weak = ui.as_weak();
        let state = state.clone();
        let tx = tx.clone();
        ui.on_manage_action(move |action| {
            let Some(w) = weak.upgrade() else { return; };
            let mut m = state.borrow_mut();
            match action.as_str() {
                "uninstall" if w.get_manage_open() && w.get_manage_confirm() => m.uninstall_game(tx.clone()),
                "verify" if w.get_manage_open() => m.maintain("verify", "", "", tx.clone()),
                "open" if w.get_manage_open() => {
                    let path = m.active.as_ref().and_then(|v| install::executable_path(&m.folder, v).ok())
                        .and_then(|p| p.parent().map(Path::to_owned)).filter(|p| p.is_dir())
                        .unwrap_or_else(|| m.folder.clone());
                    let tx = tx.clone();
                    std::thread::spawn(move || {
                        let op = || -> Result<()> {
                            anyhow::ensure!(path.is_absolute() && path.is_dir(), "pasta indisponível");
                            #[cfg(windows)]
                            Command::new("explorer.exe").arg(path).spawn()?;
                            #[cfg(not(windows))]
                            anyhow::ensure!(Command::new("xdg-open").arg(path).status()?.success(),
                                "o gerenciador de arquivos não abriu a pasta");
                            Ok(())
                        };
                        let _ = tx.send(Notification::OpenInstall(op()));
                    });
                }
                _ => return,
            }
            m.paint(&w);
        });
    }
    {
        let weak = ui.as_weak();
        let model = state.clone();
        let tx = tx.clone();
        ui.on_maintenance_action(move |action, destination, proof| {
            let mut m = model.borrow_mut();
            match action.as_str() {
                "play-log" => m.open_player_log(&tx),
                "retry-runtime" => m.retry_alternative(&tx),
                _ => m.maintain(action.as_str(), destination.as_str(), proof.as_str(), tx.clone()),
            }
            if let Some(w) = weak.upgrade() { m.paint(&w); }
        });
    }
    {
        let model = Rc::clone(state);
        let weak = ui.as_weak();
        let tx = tx.clone();
        ui.on_check_launcher_update(move || {
            let mut m = model.borrow_mut();
            if m.launcher_available.is_some() { m.check_launcher_update(tx.clone()); }
            else { m.check_launcher_catalog(tx.clone()); }
            if let Some(ui) = weak.upgrade() { m.paint(&ui); }
        });
    }
    {
        let state = Rc::clone(state);
        let weak = ui.as_weak();
        let tx = tx.clone();
        ui.on_startup_update_action(move |action| {
            let Some(ui) = weak.upgrade() else { return; };
            if !ui.get_startup_update_open() { return; }
            let action = action.as_str();
            let mut m = state.borrow_mut();
            let (game, launcher) = m.startup_updates.ready().unwrap_or_default();
            if action == "game" && (!ui.get_startup_game_action_enabled()
                || m.busy != Busy::Idle || !m.newer()
                || m.remote.as_ref().map(|r| r.asset_id) != game || game.is_none()) { return; }
            if action == "launcher" && (!ui.get_startup_launcher_action_enabled() || !m.can_query_launcher()
                || m.launcher_available.as_ref().map(|offer| offer.version.as_str()) != launcher
                || launcher.is_none()) { return; }
            match action {
                "later" => {
                    if game.is_some() { m.auto_declined = game; }
                    m.startup_updates.dismiss();
                }
                "launcher" => {
                    m.startup_updates.take_launcher();
                    m.check_launcher_update(tx.clone());
                }
                "game" => {
                    // This is an explicit manual action, not a new automatic
                    // retry while the normal primary flow checks prerequisites.
                    m.auto_declined = game;
                    m.startup_updates.take_game();
                }
                _ => return,
            }
            m.paint(&ui);
            // Use the same package confirmation, profile and space checks as the normal button.
            drop(m);
            if action == "game" { ui.invoke_primary(); }
        });
    }
    {
        let model = Rc::clone(state);
        let weak = ui.as_weak();
        ui.on_apply_launcher_update(move || {
            if let Some(w) = weak.upgrade() {
                let mut m = model.borrow_mut();
                if m.can_apply_launcher_update() && w.get_report_draft().as_str() == m.report_baseline {
                    m.apply_launcher_on_exit = true;
                    drop(m);
                    if w.hide().is_err() {
                        model.borrow_mut().apply_launcher_on_exit = false;
                    }
                } else {
                    m.launcher_update_message = "Feche o jogo, aguarde a tarefa atual ou salve o rascunho primeiro.".into();
                    m.paint(&w);
                }
            }
        });
    }
    {
        let model = Rc::clone(state);
        let weak = ui.as_weak();
        let tx = tx.clone();
        ui.on_toggle_desktop_launcher(move || {
            let Some(w) = weak.upgrade() else { return; };
            let mut m = model.borrow_mut();
            let Some(action) = m.desktop_action else { return; };
            if !m.can_maintain() || m.launcher_update_busy || m.launcher_update.is_some() {
                w.set_confirm_desktop_removal(false);
                return;
            }
            if action == distribution::DesktopAction::Remove && !w.get_confirm_desktop_removal() {
                w.set_confirm_desktop_removal(true);
                return;
            }
            w.set_confirm_desktop_removal(false);
            let sender = tx.clone();
            // Hold the existing exclusive maintenance gate through copy, sync and rename.
            // The window stays responsive; closing defers until DesktopDone.
            match std::thread::Builder::new().name("cl2-menu".into()).spawn(move || {
                let result = distribution::apply_desktop(action);
                let _ = sender.send(Notification::DesktopDone(result));
            }) {
                Ok(_) => {
                    m.busy = Busy::Restoring;
                    m.desktop_working = true;
                    m.desktop_status = "Atualizando o menu de aplicativos…".into();
                }
                Err(error) => m.desktop_status = format!("Não foi possível iniciar: {error}"),
            }
            m.paint(&w);
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_primary(move || {
            let mut m = m.borrow_mut();
            if m.beta_settings_offer() && m.busy == Busy::Idle {
                if let Some(w) = w.upgrade() {
                    w.invoke_set_page_with_mode(4);
                    w.set_settings_group(0);
                }
                return;
            }
            if m.newer() && m.busy == Busy::Idle {
                let Some(w) = w.upgrade() else { return; };
                if w.get_install_open() || w.get_manage_open() { return; }
                let Some(candidate) = m.remote.clone() else { return; };
                let offer = (candidate.asset_id, candidate.sha256.clone(), m.folder.clone());
                m.picker_epoch = m.picker_epoch.wrapping_add(1);
                m.picker_busy = false;
                m.picker_notice.clear();
                m.initial_path = None;
                w.set_parent_input("".into());
                m.install_offer = Some(offer.clone());
                m.install_offer_space = None;
                let verb = if m.paused_offer() { "Retomar" } else if m.active_complete() { "Atualizar" } else { "Instalar" };
                w.set_install_verb(verb.into());
                w.set_install_tag(candidate.tag.as_str().into());
                w.set_install_size(format!("{:.1} MiB", candidate.size as f64 / (1024.0 * 1024.0)).into());
                w.set_install_folder(m.folder.to_string_lossy().into_owned().into());
                w.set_install_shortcut(false);
                w.set_install_open(true);
                let notify = tx.clone();
                std::thread::spawn(move || {
                    let space = install::estimate_install_space(&offer.2, &candidate);
                    let _ = notify.send(Notification::InstallSpace(offer, space));
                });
            } else if !m.active_complete() && m.repairable() && m.busy == Busy::Idle {
                m.start_install_job(tx.clone(), true);
            } else {
                m.play(&tx);
            }
            if let Some(w) = w.upgrade() {
                m.paint(&w);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_pick_folder(move |typed| {
            let Some(ui) = w.upgrade() else { return; };
            let mut m = m.borrow_mut();
            if !ui.get_install_open() || m.picker_busy || m.install_offer.is_none()
                || m.active.is_some() || m.anchor != m.folder { return; }
            let Some(candidate) = &m.remote else { return; };
            let bytes = candidate.size;
            let anchor = m.anchor.clone();
            m.picker_epoch = m.picker_epoch.wrapping_add(1);
            let epoch = m.picker_epoch;
            m.picker_busy = true;
            m.picker_notice.clear();
            let path = typed.as_str().trim().to_owned();
            ui.set_parent_input("".into());
            let notify = tx.clone();
            let result = std::thread::Builder::new().name("cl2-folder-picker".into()).spawn(move || {
                let result = (|| -> Result<_> {
                    let parent = if path.is_empty() { initial_folder::pick()? } else { Some(PathBuf::from(path)) };
                    parent.map(|p| storage_tools::library::initial_destination(&anchor, &p, bytes)).transpose()
                })();
                let _ = notify.send(Notification::FolderPreview(epoch, result));
            });
            if let Err(e) = result {
                m.picker_busy = false;
                m.picker_notice = format!("Não consegui abrir o seletor: {e}");
            }
            m.paint(&ui);
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_reset_folder(move || {
            let Some(ui) = w.upgrade() else { return; };
            let mut m = m.borrow_mut();
            if !ui.get_install_open() || m.picker_busy { return; }
            ui.set_parent_input("".into());
            m.initial_path = None;
            m.picker_notice.clear();
            m.paint(&ui);
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_install_confirmed(move || {
            let Some(w) = w.upgrade() else { return; };
            let mut m = m.borrow_mut();
            if !w.get_install_open() || !w.get_install_can_confirm() || !w.get_parent_input().is_empty()
                || m.picker_busy || m.install_offer_space.is_none() || m.close_pending { return; }
            m.install_offer_space = None;
            let offer = m.install_offer.take();
            let shortcut = w.get_install_shortcut();
            w.set_install_open(false);
            let same = offer.is_some_and(|(id, hash, root)| root == m.folder
                && m.remote.as_ref().is_some_and(|c| c.asset_id == id && c.sha256 == hash));
            if same && m.newer() && !m.prefs.offline && m.can_maintain()
                && !m.launcher_update_busy && m.active.is_none() && m.anchor == m.folder
                && let Some(path) = m.initial_path.take().map(|pair| pair.0) {
                let bytes = m.remote.as_ref().expect("same checked above").size;
                let anchor = m.anchor.clone();
                let old = m.launcher_lock.clone();
                let prefs = m.prefs.clone();
                let notify = tx.clone();
                m.busy = Busy::Restoring;
                m.message = "Preparando a pasta de instalação…".into();
                if let Err(e) = std::thread::Builder::new().name("cl2-create-library".into()).spawn(move || {
                    let choice = storage_tools::library::choose_initial(&anchor, &old, &path, bytes,
                        |dir| write_preferences(dir, &prefs)).map(|lock| (path, Arc::new(lock)));
                    let _ = notify.send(Notification::FolderChosen(choice, shortcut));
                }) {
                    m.busy = Busy::Idle;
                    m.message = format!("Não foi possível preparar a pasta: {e}");
                }
            } else if same && m.newer() && m.busy == Busy::Idle && !m.prefs.offline && m.initial_path.is_none() {
                m.start_install(tx.clone());
                m.shortcut_after_install = shortcut && m.busy == Busy::Downloading;
            } else {
                m.toast("A oferta mudou. Abra a instalação novamente.", true);
            }
            m.paint(&w);
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_play_installed(move || {
            let mut m = m.borrow_mut();
            m.play(&tx);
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
                m.start_install_job(tx.clone(), true);
            }
            if let Some(w) = w.upgrade() {
                m.paint(&w);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_rollback(move || {
            let mut m = m.borrow_mut();
            if m.busy != Busy::Idle || m.launch_pending || m.close_pending || m.game_running() || m.friends_loading || game_process::profile::probe(&m.folder).unwrap_or(true) {
                return;
            }
            let Some(previous) = install::previous(&m.folder) else { return; };
            if !m.rollback_until.take().is_some_and(|(id, until)| id == previous.asset_id && Instant::now() < until) {
                m.rollback_until = Some((previous.asset_id, Instant::now() + Duration::from_secs(30)));
                m.message = "A versão anterior pode não ler seus saves. Vou copiar os saves locais antes de trocar. Confirme em até 30 segundos.".into();
                if let Some(ui) = w.upgrade() { m.paint(&ui); }
                return;
            }
            m.busy = Busy::Restoring;
            m.message = "Verificando a versão anterior antes de copiar os saves…".into();
            let folder = m.folder.clone();
            let lock = Arc::clone(&m.launcher_lock);
            let tx = tx.clone();
            std::thread::spawn(move || {
                let _lock = lock;
                let rollback = (|| {
                    let selected = install::selected(&folder).context("versão atual não selecionada")?;
                    let lease = if compat::uses_compat(&previous.executable) && !compat::uses_compat(&selected.executable) {
                        game_process::profile::lease_for_compat_target(&folder)?
                    } else {
                        game_process::profile::lease_library(&folder)?
                    };
                    let old = install::validate_previous(&folder)?;
                    anyhow::ensure!(old.asset_id == previous.asset_id && old.directory == previous.directory,
                        "a versão anterior mudou; confirme novamente");
                    anyhow::ensure!(active_identity(install::selected(&folder).as_ref()) == active_identity(Some(&selected)),
                        "a versão atual mudou; confirme novamente");
                    let backup = saves::backup_transition_checked(&folder, &selected.executable, &old.executable,
                        || lease.check())?;
                    Ok((old, backup, lease))
                })();
                let _ = tx.send(Notification::RollbackReady(rollback));
            });
            if let Some(w) = w.upgrade() {
                m.paint(&w);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_test_invite(move || {
            let mut model = m.borrow_mut();
            if model.invite_test_pending {
                return;
            }
            model.invite_test_pending = true;
            model.invite_test_status = "Enviando um aviso local de teste…".into();
            let tx = tx.clone();
            std::thread::spawn(move || {
                let _ = tx.send(Notification::InviteTest(invites::test_notification()));
            });
            if let Some(w) = w.upgrade() { model.paint(&w); }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_cancel_transfer(move || {
            let mut m = m.borrow_mut();
            let pause = m.can_pause();
            let phase = if pause { TRANSFER_PAUSED } else { TRANSFER_CANCELLED };
            if m.busy != Busy::Downloading || !claim_transfer(&m.transfer_phase, phase) {
                if let Some(w) = w.upgrade() { m.paint(&w); }
                return;
            }
            m.cancel.store(true, Ordering::Relaxed);
            m.message = if pause { "Pausando…" } else { "Cancelando…" }.into();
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
                let mut proposed = m.prefs.clone();
                if m.busy == Busy::Restoring {
                    sync_preferences_controls(&ui, &m.prefs);
                    ui.set_preferences_status("Aguarde a manutenção da instalação.".into());
                    return;
                }
                proposed.appearance = Appearance {
                    cover: ui.get_cover_choice(), accent: ui.get_theme_accent(),
                    contrast: ui.get_theme_contrast(), opacity: ui.get_theme_opacity(),
                    startup_sound: ui.get_startup_sound(),
                    action_sounds: ui.get_action_sounds(),
                    night_silence: ui.get_night_silence(),
                    sound_volume: ui.get_sound_volume().clamp(0, 100) as u8,
                    light_launcher: ui.get_launcher_light(),
                    pins: pins([ui.get_nav_pin_1(), ui.get_nav_pin_2(), ui.get_nav_pin_3()]),
                };
                proposed.invite_notifications = ui.get_invite_notifications();
                proposed.beta = ui.get_beta();
                proposed.auto = ui.get_auto_update();
                proposed.low_profile = ui.get_low_profile();
                proposed.game_quality = ui.get_game_quality().clamp(0, 3);
                proposed.reduce_motion = ui.get_reduce_motion();
                proposed.background_downloads = ui.get_background_downloads();
                proposed.download_rate = ui.get_download_rate().clamp(0, 10240) as u64;
                let beta_changed = m.prefs.beta != proposed.beta;
                let update_changed = beta_changed || m.prefs.auto != proposed.auto;
                if let Err(e) = write_preferences(&m.folder, &proposed) {
                    sync_preferences_controls(&ui, &m.prefs);
                    ui.set_preferences_status(format!("Preferências não alteradas: {e:#}").into());
                    return;
                }
                m.prefs = proposed;
                ui.set_preferences_status("".into());
                if update_changed {
                    m.auto_declined = None;
                    m.install_retry_count = 0;
                    m.install_retry_at = Instant::now();
                }
                if beta_changed {
                    m.remote = None;
                    m.radar = None;
                    m.release_diagnostic = None;
                    m.blocked_newer = None;
                    m.last_catalog = None;
                    let now = Instant::now();
                    m.next_check = m.rate_limited_until.filter(|until| *until > now).unwrap_or(now);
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
        ui.on_social_submit(move |verb, target| {
            let mut m = m.borrow_mut();
            m.social_action(tx.clone(), verb.as_str(), target.as_str());
            if let Some(ui) = w.upgrade() { m.paint(&ui); }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_social_cycle(move |inbox| {
            if let Some(ui) = w.upgrade() { m.borrow().live_card(&ui, inbox, true, None); }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_choose_recipient(move |id| {
            if let Some(ui) = w.upgrade() && ui.get_social_sync_enabled() &&
                ui.get_presence_current() >= 0 && !id.is_empty() {
                m.borrow().live_card(&ui, false, false, Some(id.as_str()));
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_apply_presence(move |index| {
            let Some(mode) = costa_livre_launcher::social::MODES.get(index as usize) else { return; };
            let mut m = m.borrow_mut();
            m.social_action(tx.clone(), "presence", mode);
            if let Some(ui) = w.upgrade() { m.paint(&ui); }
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
        ui.on_stage_room_link(move |value| {
            let mut m = m.borrow_mut();
            let accepted = m.receive_room_link(value.as_str());
            if let Some(ui) = w.upgrade() {
                if accepted { ui.set_room_link_input("".into()); }
                m.paint(&ui);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_enter_room_link(move || {
            let mut m = m.borrow_mut();
            if let Some(ui) = w.upgrade() {
                if ui.get_room_link_input().is_empty() { m.play_invite(&tx); }
                m.paint(&ui);
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_discard_room_link(move || {
            let mut m = m.borrow_mut();
            if let Some(expected) = m.pending_room_link.clone() {
                use costa_livre_launcher::invite_link as link;
                match link::clear_if_current(&m.anchor, &expected) {
                    Ok(removed) => {
                        m.room_link_revision = m.room_link_revision.wrapping_add(1);
                        m.pending_room_link = link::load(&m.anchor);
                        m.room_link_notice.clear();
                        m.toast(if removed { "Convite removido deste launcher." } else {
                            "O convite mudou ou expirou. Nada novo foi removido."
                        }, false);
                    }
                    Err(e) => m.room_link_notice = format!("Não consegui remover o convite local: {e}"),
                }
            }
            if let Some(ui) = w.upgrade() { m.paint(&ui); }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_city_changed(move || {
            if let Some(ui) = w.upgrade() {
                let mut m = m.borrow_mut();
                let desired = ui.get_city().clamp(0, 2) as u8;
                if desired == m.prefs.city { return; }
                let mut proposed = m.prefs.clone();
                proposed.city = desired;
                if let Err(e) = write_preferences(&m.folder, &proposed) {
                    let original = m.prefs.city;
                    drop(m);
                    ui.set_city(i32::from(original));
                    ui.set_preferences_status(format!("Cidade não alterada: {e:#}").into());
                } else {
                    m.prefs = proposed;
                    ui.set_preferences_status("".into());
                }
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_generate_report(move || {
            if let Some(ui) = w.upgrade() {
                let mut m = m.borrow_mut();
                let baseline = m.report_baseline.clone();
                if !accept_report_discard(&mut m.report_discard_until, &baseline,
                    ui.get_report_draft().as_str(), ReportDiscard::Recreate, Instant::now())
                {
                    ui.set_report_status("Rascunho editado. Clique em Recriar de novo em até 20 s para descartar, ou salve a cópia.".into());
                    return;
                }
                let tag = m.active.as_ref().map(|a| a.tag.as_str());
                let draft = reports::draft(m.platform.name(), tag, m.report_stage);
                ui.set_report_draft(draft.as_str().into());
                m.report_baseline = draft;
                ui.set_report_status("Rascunho recriado com a versão e a etapa atuais.".into());
            }
        });
    }
    {
        let w = ui.as_weak();
        let m = Rc::clone(state);
        ui.on_save_report(move || {
            if let Some(ui) = w.upgrade() {
                let mut m = m.borrow_mut();
                let draft = ui.get_report_draft();
                match reports::save(&m.folder, draft.as_str()) {
                    Ok(path) => {
                        m.report_baseline = draft.to_string();
                        m.report_discard_until = None;
                        ui.set_report_status(format!("Salvo em {}", path.display()).into());
                    },
                    Err(e) => ui.set_report_status(format!("Não consegui salvar: {e}").into()),
                }
            }
        });
    }
    {
        let w = ui.as_weak();
        let tx = tx.clone();
        ui.on_open_issues(move || {
            if let Some(ui) = w.upgrade() {
                ui.set_report_status("Solicitando ao navegador…".into());
            }
            open_browser("https://github.com/mibel10/CostaLivre2-Launcher/issues/new".into(), true, tx.clone());
        });
    }
    {
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_runtime_docs(move || {
            if let Some(runtime) = m.borrow().runtime_hint() {
                open_browser(runtime.guide().into(), false, tx.clone());
            }
        });
    }
    {
        let m = Rc::clone(state);
        let tx = tx.clone();
        ui.on_releases(move || {
            let url = m.borrow().release_diagnostic.as_ref()
                .and_then(ReleaseDiagnostic::release_url)
                .map(str::to_owned)
                .unwrap_or_else(|| format!("https://github.com/{}/releases", release::REPO));
            open_browser(url, false, tx.clone());
        });
    }
    {
        let model = Rc::clone(state);
        let tx = tx.clone();
        let weak = ui.as_weak();
        ui.on_download_hd_pack(move || {
            let mut model = model.borrow_mut();
            model.install_hd_pack(tx.clone());
            if let Some(ui) = weak.upgrade() { model.paint(&ui); }
        });
    }
    {
        let model = Rc::clone(state);
        let tx = tx.clone();
        let weak = ui.as_weak();
        ui.on_open_device_download(move |xbox| {
            let mut model = model.borrow_mut();
            let device = if xbox { release::OtherDevice::Xbox } else { release::OtherDevice::Android };
            let Some(generation) = model.begin_device_request(
                format!("Buscando o pacote oficial de {}…", device.label()),
            ) else { return };
            if let Some(ui) = weak.upgrade() { model.paint(&ui); }
            let events = tx.clone();
            std::thread::spawn(move || {
                let result = release::client().and_then(|client| release::other_device_download(&client, device));
                let _ = events.send(Notification::DeviceDownloadResolved(generation, device, result));
            });
        });
    }
    {
        let model = Rc::clone(state);
        let tx = tx.clone();
        let weak = ui.as_weak();
        ui.on_open_device_catalog(move || {
            let mut model = model.borrow_mut();
            let Some(generation) = model.begin_device_request("Abrindo catálogo oficial…".into()) else { return };
            if let Some(ui) = weak.upgrade() { model.paint(&ui); }
            let tx = tx.clone();
            std::thread::spawn(move || {
                let result = open_browser_link(&format!("https://github.com/{}/releases", release::REPO));
                let _ = tx.send(Notification::DeviceCatalogOpened(generation, result));
            });
        });
    }
}

fn open_browser_link(url: &str) -> Result<()> {
    #[cfg(windows)]
    let status = Command::new("rundll32.exe")
        .arg("url.dll,FileProtocolHandler").arg(url).status();
    #[cfg(not(windows))]
    let status = Command::new("xdg-open").arg(url).status();
    let status = status.context("comando indisponível")?;
    anyhow::ensure!(status.success(), "o sistema não aceitou a abertura ({status})");
    Ok(())
}

fn open_browser(url: String, report: bool, events: mpsc::Sender<Notification>) {
    std::thread::spawn(move || {
        let result = open_browser_link(&url);
        let _ = events.send(Notification::BrowserOpened { report, result });
    });
}

type UiAction = (&'static str, fn(&Launcher));
// Use the same pin callbacks and caps as the pointer UI. Both labels and
// focus identifiers are static so polling never allocates one per frame.
const PIN_ACTIONS: [(UiAction, UiAction); 7] = [
    (("Alternar aba Jogo", |w| w.invoke_toggle_pin(0)), ("Mover jogo", |w| w.invoke_promote_pin(0))),
    (("Alternar aba Notícias", |w| w.invoke_toggle_pin(1)), ("Mover notícias", |w| w.invoke_promote_pin(1))),
    (("Alternar aba Amigos", |w| w.invoke_toggle_pin(2)), ("Mover amigos", |w| w.invoke_promote_pin(2))),
    (("Alternar aba Versões", |w| w.invoke_toggle_pin(3)), ("Mover versões", |w| w.invoke_promote_pin(3))),
    (("Alternar aba Opções", |w| w.invoke_toggle_pin(4)), ("Mover opções", |w| w.invoke_promote_pin(4))),
    (("Alternar aba Suporte", |w| w.invoke_toggle_pin(5)), ("Mover suporte", |w| w.invoke_promote_pin(5))),
    (("Alternar aba Ferramentas", |w| w.invoke_toggle_pin(6)), ("Mover ferramentas", |w| w.invoke_promote_pin(6))),
];

fn primary_action_id(ui: &Launcher) -> &'static str {
    match ui.get_action_text().as_str() {
        "Opções de beta" => "Opções de beta",
        "Retomar" => "Retomar",
        "Atualizar" => "Atualizar",
        "Instalar" => "Instalar",
        "Reparar" => "Reparar",
        _ => "Jogar",
    }
}

// Localization and temporary labels do not change the actual focus target.
fn action_focus_key(label: &str) -> &'static str {
    match label {
        "Jogar" | "Atualizar" | "Instalar" | "Reparar" | "Retomar" | "Opções de beta" => "play",
        "Jogar instalada" => "play-installed",
        "Pausar download" | "Cancelar download" | "Recuperar instalação" | "Ver release" | "Buscar update" | "Configurar conexão" | "Instalar Wine" | "Guia do Proton" => "status",
        "Mais atalhos" => "home-more",
        "Última atualização" => "home-news",
        "Entrar com convite" => "home-room",
        "Ver amigos e convites" => "home-friends",
        "Estúdio" => "home-studio",
        "Trocar cidade" => "play-city",
        "Interface completa" => "mode-exit",
        "Downloads" => "mode-updates",
        "Diagnóstico de abertura" => "launch-diagnosis",
        "Abrir log desta tentativa" => "launch-log",
        "Testar outro runtime" => "launch-retry",
        "Pausar no sofá" | "Cancelar no sofá" => "couch-cancel",
        "Opções no sofá" => "couch-options",
        "Gerenciar instalação" => "manage",
        "Atualização do launcher" => "launcher-notice",
        "Meu PC roda?" => "pc-open",
        "Voltar do teste" => "pc-back",
        "Verificar este PC" => "pc-summary",
        "Testar vídeo" => "pc-video",
        "Exportar diagnóstico" => "pc-export",
        "Usar perfil Leve" => "pc-low",
        "Abrir local" => "manage-folder",
        "Verificar arquivos" => "manage-verify",
        "Reparar no painel" => "manage-repair",
        "Desinstalar…" => "manage-remove",
        "Manter instalação" => "manage-keep",
        "Desinstalar jogo" => "manage-confirm",
        "Fechar gerenciamento" => "manage-close",
        "Cancelar instalação nova" => "install-back",
        "Confirmar instalação" => "install-confirm",
        "Alternar atalho" => "install-shortcut",
        "Escolher pasta" => "install-pick",
        "Usar pasta padrão" => "install-reset",
        "Miniplayer" => "mode-mini",
        "Modo sofá" => "mode-couch",
        "Abrir releases" => "news-open",
        "Sincronizar amigos" => "friends-refresh",
        "Alternar presença" => "friends-choose",
        "Aplicar presença" => "friends-apply",
        "Ver convite recebido" => "friends-offer-view",
        "Próximo convite" => "friends-offer-next",
        "Entrar na sala do amigo" => "friends-offer-accept",
        "Recusar convite" => "friends-offer-decline",
        "Próximo amigo" => "friends-recipient-next",
        "Convidar amigo" => "friends-recipient-send",
        "Cancelar convite" => "friends-recipient-cancel",
        "Guardar convite" => "friends-stage",
        "Próxima seção" => "settings-section",
        "Trocar capa" => "settings-cover",
        "Trocar destaque" => "settings-accent",
        "Contraste" => "settings-contrast",
        "Opacidade" => "settings-opacity",
        "Vinheta" => "settings-startup",
        "Ouvir vinheta" => "settings-preview-start",
        "Alternar offline" => "tools-offline",
        "Verificar saves" => "tools-verify",
        "Usar Wine" => "tools-wine",
        "Usar Proton" => "tools-proton",
        "Backup dos saves" => "tools-backup",
        "Cancelar manutenção" => "tools-cancel",
        "Alternar aba Jogo" => "pin-0",
        "Mover jogo" => "promote-0",
        "Alternar aba Notícias" => "pin-1",
        "Mover notícias" => "promote-1",
        "Alternar aba Amigos" => "pin-2",
        "Mover amigos" => "promote-2",
        "Alternar aba Versões" => "pin-3",
        "Mover versões" => "promote-3",
        "Alternar aba Opções" => "pin-4",
        "Mover opções" => "promote-4",
        "Alternar aba Suporte" => "pin-5",
        "Mover suporte" => "promote-5",
        "Alternar aba Ferramentas" => "pin-6",
        "Mover ferramentas" => "promote-6",
        "Entrar pelo convite" => "friends-enter-room",
        "Limpar convite" => "friends-discard-room",
        "Buscar atualização" => "update-refresh",
        "Baixar Pacote HD · 118 MB" | "Reinstalar Pacote HD" => "download-hd-pack",
        "Baixar APK Android" => "device-android",
        "Abrir pacote Xbox" => "device-xbox",
        "Ver versões oficiais" => "device-catalog",
        "Reparar instalação" => "update-repair",
        "Voltar de versão" | "Confirmar restauração" => "update-rollback",
        "Pausar instalação" | "Cancelar instalação" => "update-cancel",
        "Alternar auto-update" => "settings-auto",
        "Alternar beta" => "settings-beta",
        "Alternar alertas de convite" => "settings-invites",
        "Testar aviso de convite" => "settings-invite-test",
        "Alternar modo leve" => "settings-light",
        "Modo leve do launcher" => "settings-launcher-light",
        "Sons do launcher" => "settings-sounds",
        "Modo noturno" => "settings-quiet",
        "Volume do launcher" => "settings-volume",
        "Ouvir iniciar jogo" => "settings-preview-game",
        "Ouvir instalação pronta" => "settings-preview-install",
        "Trocar perfil do jogo" => "quality-profile",
        "Comparar perfis" => "quality-compare",
        "Reduzir animações" => "settings-motion",
        "Auto-update do launcher" => "settings-launcher-auto",
        "Buscar atualização do launcher" | "Baixar atualização do launcher" |
        "Ver release do launcher" | "Reiniciar launcher" => "settings-launcher-update",
        "Instalação no menu" => "settings-launcher-desktop",
        "Atualizar jogo na abertura" => "startup-game",
        "Atualizar launcher na abertura" | "Ver release na abertura" => "startup-launcher",
        "Lembrar depois" => "startup-later",
        "Voltar ao jogo" => "runtime-back",
        "Documentação Wine/Proton" => "runtime-docs",
        "Alternar downloads em segundo plano" => "settings-background",
        "Alternar limite de download" => "settings-rate",
        "Trocar cidade do fundo" => "settings-city",
        "Salvar rascunho" => "report-save",
        "Abrir no GitHub" => "report-open",
        "Recriar rascunho" => "report-reset",
        _ => "",
    }
}

fn maintenance(ui: &Launcher, operation: &str) {
    ui.invoke_maintenance_action(operation.into(), "".into(), "".into());
}

fn open_launcher_settings(ui: &Launcher) {
    ui.set_settings_group(0);
    ui.invoke_set_page_with_mode(4);
}

fn add_window_modes(actions: &mut Vec<UiAction>) {
    actions.push(("Miniplayer", |w| w.invoke_set_mode(1)));
    actions.push(("Modo sofá", |w| w.invoke_set_mode(2)));
}

fn page_actions(ui: &Launcher) -> Vec<UiAction> {
    let mut a: Vec<UiAction> = Vec::new();
    if ui.get_startup_update_open() {
        a.push(("Lembrar depois", |w| w.invoke_startup_update_action("later".into())));
        if !ui.get_startup_game_update().is_empty() && ui.get_startup_game_action_enabled() {
            a.push(("Atualizar jogo na abertura", |w| w.invoke_startup_update_action("game".into())));
        }
        if !ui.get_startup_launcher_update().is_empty() && ui.get_startup_launcher_action_enabled() {
            let label = if ui.get_startup_launcher_in_app() { "Atualizar launcher na abertura" }
                else { "Ver release na abertura" };
            a.push((label, |w| w.invoke_startup_update_action("launcher".into())));
        }
        return a;
    }
    if ui.get_install_open() {
        a.push(("Cancelar instalação nova", |w| w.set_install_open(false)));
        a.push(("Alternar atalho", |w| w.set_install_shortcut(!w.get_install_shortcut())));
        if ui.get_first_install() && !ui.get_picker_busy() {
            a.push(("Escolher pasta", |w| w.invoke_pick_folder(w.get_parent_input())));
            if ui.get_other_folder() { a.push(("Usar pasta padrão", Launcher::invoke_reset_folder)); }
        }
        if ui.get_install_can_confirm() && ui.get_parent_input().is_empty() {
            a.push(("Confirmar instalação", Launcher::invoke_install_confirmed));
        }
        return a;
    }
    if ui.get_manage_open() {
        if ui.get_manage_confirm() {
            a.push(("Manter instalação", Launcher::invoke_close_manage));
            if ui.get_manage_allowed() && ui.get_manage_installed() {
                a.push(("Desinstalar jogo", |w| {
                    w.invoke_manage_action("uninstall".into());
                    w.set_manage_confirm(false);
                }));
            }
        } else {
            a.push(("Abrir local", |w| w.invoke_manage_action("open".into())));
            if ui.get_manage_allowed() && ui.get_manage_installed() {
                a.push(("Verificar arquivos", |w| w.invoke_manage_action("verify".into())));
                if ui.get_can_repair() {
                    a.push(("Reparar no painel", |w| { w.set_manage_open(false); w.invoke_repair(); }));
                }
                a.push(("Desinstalar…", |w| w.set_manage_confirm(true)));
            }
            a.push(("Fechar gerenciamento", Launcher::invoke_close_manage));
        }
        return a;
    }
    if ui.get_launcher_mode() != 0 {
        if ui.get_action_enabled() { a.push((primary_action_id(ui), Launcher::invoke_primary)); }
        if ui.get_can_play_installed() && ui.get_action_text() != "Jogar" {
            a.push(("Jogar instalada", Launcher::invoke_play_installed));
        }
        if ui.get_can_cancel_transfer() {
            a.push((if ui.get_can_pause_transfer() { "Pausar no sofá" } else { "Cancelar no sofá" }, Launcher::invoke_cancel_transfer));
        } else {
            if ui.get_launch_diagnostic().is_empty() {
                a.push(("Downloads", |w| w.invoke_set_page_with_mode(3)));
            } else {
                a.push(("Diagnóstico de abertura", |w| w.invoke_set_page_with_mode(6)));
            }
        }
        if ui.get_launcher_mode() == 2 {
            a.push(("Gerenciar instalação", Launcher::invoke_open_manage));
            a.push(("Opções no sofá", open_launcher_settings));
        }
        a.push(("Interface completa", |w| w.invoke_set_mode(0)));
        return a;
    }
    match ui.get_page() {
        0 => {
            if ui.get_pc_check_open() {
                a.push(("Voltar do teste", |w| w.set_pc_check_open(false)));
                if !ui.get_pc_check_busy() {
                    a.push(("Verificar este PC", |w| w.invoke_run_pc_check(false)));
                    if ui.get_pc_test_available() {
                        a.push(("Testar vídeo", |w| w.invoke_run_pc_check(true)));
                    }
                    if ui.get_pc_report_ready() {
                        if ui.get_game_quality() != 1 || ui.get_low_profile() {
                            a.push(("Usar perfil Leve", Launcher::invoke_apply_pc_low));
                        }
                        a.push(("Exportar diagnóstico", Launcher::invoke_export_pc_report));
                    }
                }
                add_window_modes(&mut a);
                return a;
            }
            if ui.get_runtime_guide_open() {
                a.push(("Voltar ao jogo", |w| w.set_runtime_guide_open(false)));
                a.push(("Documentação Wine/Proton", Launcher::invoke_runtime_docs));
                add_window_modes(&mut a);
                return a;
            }
            if ui.get_action_enabled() {
                a.push((primary_action_id(ui), Launcher::invoke_primary));
            }
            if ui.get_can_play_installed() && ui.get_action_text() != "Jogar" {
                a.push(("Jogar instalada", Launcher::invoke_play_installed));
            }
            if ui.get_can_cancel_transfer() {
                a.push((if ui.get_can_pause_transfer() { "Pausar download" } else { "Cancelar download" }, Launcher::invoke_cancel_transfer));
            } else if !ui.get_busy() && !ui.get_runtime_help().is_empty() {
                let label = if ui.get_runtime_help() == "Instalar Wine" { "Instalar Wine" } else { "Guia do Proton" };
                a.push((label, Launcher::invoke_show_runtime_guide));
            } else if !ui.get_busy() && !ui.get_recovery_message().is_empty() && ui.get_can_rollback() {
                a.push(("Recuperar instalação", |w| w.set_page(3)));
            } else if !ui.get_busy() && ui.get_has_release_link() {
                a.push(("Ver release", Launcher::invoke_releases));
            } else if !ui.get_busy() && !ui.get_offline() && ui.get_refresh_wait().is_empty() {
                a.push(("Buscar update", Launcher::invoke_refresh));
            } else if !ui.get_busy() && ui.get_offline() {
                a.push(("Configurar conexão", |w| w.set_page(6)));
            }
            if ui.get_launch_diagnostic().is_empty() {
                a.push(("Downloads", |w| w.set_page(3)));
            } else {
                a.push(("Diagnóstico de abertura", |w| w.invoke_set_page_with_mode(6)));
            }
            if ui.get_launcher_update_available() {
                a.push(("Atualização do launcher", open_launcher_settings));
            }
            a.push(("Mais atalhos", Launcher::invoke_toggle_home_extras));
            if ui.get_home_extras_open() {
                a.push(("Meu PC roda?", Launcher::invoke_open_pc_check));
                a.push(("Gerenciar instalação", Launcher::invoke_open_manage));
                a.push(("Última atualização", |w| w.set_page(1)));
                a.push(("Entrar com convite", |w| {
                    if w.get_has_pending_room() && w.get_pending_room_ready() && w.get_room_link_input().is_empty() {
                        w.invoke_enter_room_link();
                    } else {
                        w.set_page(2);
                    }
                }));
                a.push(("Ver amigos e convites", |w| w.set_page(2)));
                add_window_modes(&mut a);
                a.push(("Estúdio", Launcher::invoke_open_studio));
                a.push(("Trocar cidade", |w| w.set_city((w.get_city() + 1) % 3)));
            }
        }
        1 => a.push(("Abrir releases", Launcher::invoke_releases)),
        2 => {
            if ui.get_social_sync_enabled() {
                a.push(("Sincronizar amigos", Launcher::invoke_social_refresh));
                if ui.get_presence_current() >= 0 {
                    if !ui.get_offer().id.is_empty() { a.push(("Ver convite recebido", Launcher::invoke_view_offer)); }
                    if ui.get_more_offers() {
                        a.push(("Próximo convite", |w| w.invoke_social_cycle(true)));
                    }
                    if !ui.get_offer().id.is_empty() {
                        if ui.get_offer_joinable() {
                            a.push(("Entrar na sala do amigo", |w| w.invoke_social_submit("accept".into(),w.get_offer().id)));
                        }
                        a.push(("Recusar convite", |w| w.invoke_social_submit("decline".into(),w.get_offer().id)));
                    }
                    if ui.get_more_recipients() {
                        a.push(("Próximo amigo", |w| w.invoke_social_cycle(false)));
                    }
                    if !ui.get_recipient().id.is_empty() {
                        if ui.get_recipient().withdraw {
                            a.push(("Cancelar convite", |w| w.invoke_social_submit("cancel".into(),w.get_recipient().id)));
                        } else {
                            a.push(("Convidar amigo", |w| w.invoke_social_submit("send".into(),w.get_recipient().id)));
                        }
                    }
                    a.push(("Alternar presença", |w| w.set_presence_choice((w.get_presence_choice() + 1) % 5)));
                    if ui.get_presence_choice() != ui.get_presence_current() {
                        a.push(("Aplicar presença", |w| w.invoke_apply_presence(w.get_presence_choice())));
                    }
                }
            }
            if !ui.get_room_link_input().is_empty() {
                a.push(("Guardar convite", |w| w.invoke_stage_room_link(w.get_room_link_input())));
            }
            if ui.get_has_pending_room() && ui.get_pending_room_ready() && ui.get_room_link_input().is_empty() {
                a.push(("Entrar pelo convite", Launcher::invoke_enter_room_link));
            }
            if ui.get_has_pending_room() { a.push(("Limpar convite", Launcher::invoke_discard_room_link)); }
        }
        3 => {
            if !ui.get_busy() && !ui.get_offline() && ui.get_refresh_wait().is_empty() {
                a.push(("Buscar atualização", Launcher::invoke_refresh));
            }
            if ui.get_can_repair() {
                a.push(("Reparar instalação", Launcher::invoke_repair));
            }
            if ui.get_can_rollback() {
                a.push((
                    if ui.get_confirm_recovery() { "Confirmar restauração" } else { "Voltar de versão" },
                    Launcher::invoke_rollback,
                ));
            }
            if ui.get_can_cancel_transfer() {
                a.push((if ui.get_can_pause_transfer() { "Pausar instalação" } else { "Cancelar instalação" }, Launcher::invoke_cancel_transfer));
            }
            if ui.get_hd_pack_available() && !ui.get_offline() {
                a.push((if ui.get_hd_pack_installed() { "Reinstalar Pacote HD" } else { "Baixar Pacote HD · 118 MB" },
                    Launcher::invoke_download_hd_pack));
            }
            if !ui.get_offline() && !ui.get_device_download_busy() {
                a.push(("Baixar APK Android", |w| w.invoke_open_device_download(false)));
                a.push(("Abrir pacote Xbox", |w| w.invoke_open_device_download(true)));
                a.push(("Ver versões oficiais", Launcher::invoke_open_device_catalog));
            }
        }
        4 => settings_actions(ui, &mut a),
        5 => {
            a.push(("Salvar rascunho", Launcher::invoke_save_report));
            a.push(("Abrir no GitHub", Launcher::invoke_open_issues));
            a.push(("Recriar rascunho", Launcher::invoke_generate_report));
        }
        6 => {
            if !ui.get_launch_diagnostic().is_empty() {
                if ui.get_launch_log_available() {
                    a.push(("Abrir log desta tentativa", |w| maintenance(w, "play-log")));
                }
                if !ui.get_launch_alternative().is_empty() {
                    a.push(("Testar outro runtime", |w| maintenance(w, "retry-runtime")));
                }
            }
            if ui.get_offline_toggle_available() {
                a.push(("Alternar offline", Launcher::invoke_toggle_offline));
            }
            if !ui.get_maintenance_busy() {
                a.push(("Verificar saves", |w| maintenance(w, "verify")));
                if ui.get_maintenance_linux() {
                    a.push(("Usar Wine", |w| maintenance(w, "wine")));
                    a.push(("Usar Proton", |w| maintenance(w, "proton")));
                }
                a.push(("Backup dos saves", |w| maintenance(w, "backup")));
            }
            if ui.get_maintenance_cancel() {
                a.push(("Cancelar manutenção", |launcher| maintenance(launcher, "cancel")));
            }
        }
        _ => {}
    }
    if ui.get_page() != 0 { add_window_modes(&mut a); }
    a
}

// Match the group actually visible, so a connected controller cannot confirm
// a preference on a hidden panel after a mouse or keyboard tab change.
fn settings_actions(ui: &Launcher, a: &mut Vec<UiAction>) {
    a.push(("Próxima seção", Launcher::invoke_next_settings_group));
    match ui.get_settings_group() {
        0 => {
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
            if !ui.get_launcher_update_ready() && ui.get_launcher_can_check() {
                let label = if !ui.get_launcher_update_available() { "Buscar atualização do launcher" }
                    else if ui.get_launcher_auto_available() && ui.get_launcher_offer_in_app() {
                        "Baixar atualização do launcher"
                    } else { "Ver release do launcher" };
                a.push((label, Launcher::invoke_check_launcher_update));
            }
            if ui.get_launcher_update_ready() && ui.get_launcher_can_apply() {
                a.push(("Reiniciar launcher", Launcher::invoke_apply_launcher_update));
            }
            if ui.get_desktop_available() && !ui.get_desktop_launcher_action().is_empty() {
                a.push(("Instalação no menu", Launcher::invoke_toggle_desktop_launcher));
            }
            if !ui.get_download_running() && !ui.get_restoring() {
                a.push(("Alternar downloads em segundo plano", |w| {
                    w.set_background_downloads(!w.get_background_downloads());
                    w.invoke_preferences_changed();
                }));
                a.push(("Alternar limite de download", |w| {
                    let next = match w.get_download_rate() {
                        0 => 2048,
                        2048 => 5120,
                        5120 => 10240,
                        _ => 0,
                    };
                    w.set_download_rate(next);
                    w.invoke_preferences_changed();
                }));
            }
        }
        1 => {
            a.push(("Alternar modo leve", |w| {
                w.set_low_profile(!w.get_low_profile());
                w.invoke_preferences_changed();
            }));
            a.push(("Trocar perfil do jogo", |w| {
                w.set_game_quality((w.get_game_quality() + 1) % 4);
                w.set_low_profile(false);
                w.invoke_preferences_changed();
            }));
            a.push(("Comparar perfis", |w| {
                w.set_quality_compare(!w.get_quality_compare());
            }));
        }
        2 => {
            a.push(("Reduzir animações", |w| {
                w.set_reduce_motion(!w.get_reduce_motion());
                w.invoke_preferences_changed();
            }));
            a.push(("Modo leve do launcher", |w| {
                w.set_launcher_light(!w.get_launcher_light());
                w.invoke_preferences_changed();
            }));
            a.push(("Trocar cidade do fundo", |w| {
                w.set_city((w.get_city() + 1) % 3)
            }));
            a.push(("Trocar capa", |w| {
                w.set_cover_choice((w.get_cover_choice() + 1) % 4);
                w.invoke_preferences_changed();
            }));
            a.push(("Trocar destaque", |w| {
                w.set_theme_accent((w.get_theme_accent() + 1) % 4);
                w.invoke_preferences_changed();
            }));
            a.push(("Contraste", |w| {
                w.set_theme_contrast(!w.get_theme_contrast());
                w.invoke_preferences_changed();
            }));
            if !ui.get_theme_contrast() {
                a.push(("Opacidade", |w| {
                    let next = match w.get_theme_opacity() {
                        80 | 85 | 90 | 95 => w.get_theme_opacity() + 5,
                        _ => 80,
                    };
                    w.set_theme_opacity(next);
                    w.invoke_preferences_changed();
                }));
            }
        }
        3 => {
            a.push(("Vinheta", |w| {
                w.set_startup_sound(!w.get_startup_sound());
                w.invoke_preferences_changed();
            }));
            a.push(("Sons do launcher", |w| {
                w.set_action_sounds(!w.get_action_sounds());
                w.invoke_preferences_changed();
            }));
            a.push(("Modo noturno", |w| {
                w.set_night_silence(!w.get_night_silence());
                w.invoke_preferences_changed();
            }));
            a.push(("Volume do launcher", Launcher::invoke_step_sound_volume));
            if !ui.get_night_silence() && ui.get_sound_volume() > 0 {
                a.push(("Ouvir vinheta", Launcher::invoke_preview_startup_sound));
                a.push(("Ouvir iniciar jogo", |w| w.invoke_preview_action_sound(false)));
                a.push(("Ouvir instalação pronta", |w| w.invoke_preview_action_sound(true)));
            }
        }
        4 => {
            a.push(("Alternar alertas de convite", |w| {
                w.set_invite_notifications(!w.get_invite_notifications());
                w.invoke_preferences_changed();
            }));
            if !ui.get_invite_test_pending() {
                a.push(("Testar aviso de convite", Launcher::invoke_test_invite));
            }
        }
        5 => {
            let pins = [ui.get_nav_pin_1(), ui.get_nav_pin_2(), ui.get_nav_pin_3()];
            for (i, &(toggle, promote)) in PIN_ACTIONS.iter().enumerate() {
                let pinned = pins.contains(&(i as i32));
                if pinned || pins[2] < 0 {
                    a.push(toggle);
                }
                if pinned && pins[0] != i as i32 {
                    a.push(promote);
                }
            }
        }
        _ => {}
    }
}

fn scrollable(ui: &Launcher) -> bool {
    ui.get_manage_open() || ui.get_install_open() || (ui.get_launcher_mode() == 0 &&
        (matches!(ui.get_page(), 1..=4 | 6) || ui.get_pc_check_open() || ui.get_runtime_guide_open()))
}

#[cfg(test)]
mod pad_navigation_tests;

#[derive(Default)]
struct PadUi {
    tab: i32,
    mode: i32,
    group: i32,
    popup: (bool, bool, bool, bool, bool, bool),
    virtual_sequence: i32,
    showed_controller_tip: bool,
    focus: Option<&'static str>,
    hint_key: Option<(i32, u128, Option<&'static str>, &'static str, &'static str)>,
}
impl PadUi {
    fn switch_context(&mut self, ui: &Launcher) {
        let popup = (
            ui.get_manage_open(), ui.get_manage_confirm(), ui.get_install_open(),
            ui.get_pc_check_open(), ui.get_runtime_guide_open(), ui.get_startup_update_open(),
        );
        let group = if ui.get_page() == 4 { ui.get_settings_group() } else { 0 };
        if self.tab != ui.get_page() || self.mode != ui.get_launcher_mode()
            || self.popup != popup || self.group != group
        {
            self.group = group;
            self.tab = ui.get_page();
            self.mode = ui.get_launcher_mode();
            self.popup = popup;
            self.focus = None;
            self.hint_key = None;
            // Changing the available action must never re-use an old focus marker.
            ui.set_pad_focus("".into());
        }
    }
}
fn poll_pad(ui: &Launcher, pad: &mut GamepadInput, nav: &mut PadUi) {
    let focused = ui
        .window()
        .with_winit_window(|w| w.has_focus())
        .unwrap_or(false);
    nav.switch_context(ui);
    let mut actions = pad.poll(focused);
    let (confirm_glyph, back_glyph, bumper_glyph) = pad.family().hint();
    let connected = pad.status() == PadStatus::Connected;
    if connected && !nav.showed_controller_tip {
        nav.showed_controller_tip = true;
        ui.invoke_show_controller_tip();
    }
    if ui.get_pad_confirm_glyph().as_str() != confirm_glyph { ui.set_pad_confirm_glyph(confirm_glyph.into()); }
    if ui.get_pad_back_glyph().as_str() != back_glyph { ui.set_pad_back_glyph(back_glyph.into()); }
    let seq = ui.get_virtual_pad_sequence();
    if seq != nav.virtual_sequence {
        nav.virtual_sequence = seq;
        if let Some(action) = match ui.get_virtual_pad_action() {
            1 => Some(PadAction::PreviousAction),
            2 => Some(PadAction::NextAction),
            3 => Some(PadAction::Confirm),
            4 => Some(PadAction::Back),
            _ => None,
        } {
            actions.push(action);
        }
    }
    navigate(ui, nav, actions);
    update_controller_hint(
        ui, nav, connected, confirm_glyph, back_glyph, bumper_glyph,
    );
}

// Kept independent of the physical device backend for deterministic navigation tests.
fn navigate(ui: &Launcher, nav: &mut PadUi, actions: impl IntoIterator<Item = PadAction>) {
    for ev in actions {
        nav.switch_context(ui);
        let previous = (nav.popup, nav.tab, nav.mode, nav.group);
        if nav.focus.is_none() {
            nav.focus = page_actions(ui).first().map(|a| a.0);
        }
        match ev {
            PadAction::PreviousTab | PadAction::NextTab if ui.get_launcher_mode() == 0 && !ui.get_manage_open()
                && !ui.get_install_open() && !ui.get_startup_update_open() => {
                let current = (0..7).find(|i| ui.invoke_ordered_page(*i) == ui.get_page()).unwrap_or(0);
                let step = if ev == PadAction::NextTab { 1 } else { -1 };
                ui.set_page(ui.invoke_ordered_page((current + step).rem_euclid(7)));
            }
            PadAction::PreviousTab | PadAction::NextTab => {}
            PadAction::Back if ui.get_startup_update_open() => ui.invoke_startup_update_action("later".into()),
            PadAction::Back if ui.get_install_open() => ui.set_install_open(false),
            PadAction::Back if ui.get_manage_open() => ui.invoke_close_manage(),
            PadAction::Back if ui.get_launcher_mode() != 0 => ui.invoke_set_mode(0),
            PadAction::Back if ui.get_page() == 0 && ui.get_pc_check_open() => ui.set_pc_check_open(false),
            PadAction::Back if ui.get_runtime_guide_open() => ui.set_runtime_guide_open(false),
            PadAction::Back if ui.get_page() == 0 && ui.get_home_extras_open() => {
                ui.set_home_extras_open(false);
                nav.focus = Some("Mais atalhos");
            }
            PadAction::Back => ui.set_page(0),
            PadAction::ScrollPrevious | PadAction::ScrollNext if scrollable(ui) => {
                ui.set_pad_scroll_direction(if ev == PadAction::ScrollNext { 1 } else { -1 });
                ui.set_pad_scroll_sequence(ui.get_pad_scroll_sequence().wrapping_add(1));
            }
            PadAction::PreviousAction | PadAction::NextAction | PadAction::ScrollPrevious | PadAction::ScrollNext => {
                let forward = matches!(ev, PadAction::NextAction | PadAction::ScrollNext);
                let actions = page_actions(ui);
                let n = actions.len();
                if n > 0 {
                    let current = actions.iter().position(|a| Some(a.0) == nav.focus);
                    let idx = match current {
                        Some(i) if forward => (i + 1) % n,
                        Some(i) => (i + n - 1) % n,
                        None if forward => 0,
                        None => n - 1,
                    };
                    nav.focus = Some(actions[idx].0);
                }
            }
            PadAction::Confirm => {
                if let Some((_, f)) = page_actions(ui).iter().find(|a| Some(a.0) == nav.focus) {
                    let was_rollback = nav.focus == Some("Voltar de versão");
                    f(ui);
                    if was_rollback && ui.get_confirm_recovery() {
                        nav.focus = Some("Confirmar restauração");
                    }
                } else {
                    // If the selected action disappeared, do not execute its replacement.
                    nav.focus = None;
                }
            }
        }
        nav.switch_context(ui);
        // A queued second confirmation belongs to the previous surface, not to
        // the one just opened. In particular, never double-confirm a removal.
        if ev == PadAction::Confirm || previous != (nav.popup, nav.tab, nav.mode, nav.group) { break; }
    }
}

fn update_controller_hint(
    ui: &Launcher, nav: &mut PadUi, connected: bool,
    confirm_glyph: &'static str, back_glyph: &'static str, bumper_glyph: &'static str,
) {
    nav.switch_context(ui);
    let hint = if connected || ui.get_launcher_mode() == 2 || ui.get_manage_open() || ui.get_install_open()
        || ui.get_startup_update_open() {
        let flags = [
            ui.get_invite_test_pending(),
            ui.get_action_enabled(),
            ui.get_can_play_installed(),
            ui.get_download_running(),
            ui.get_busy(),
            ui.get_can_rollback(),
            ui.get_has_release_link(),
            ui.get_social_sync_enabled(),
            ui.get_presence_current() >= 0,
            ui.get_presence_choice() != ui.get_presence_current(),
            ui.get_more_offers(),
            !ui.get_offer().id.is_empty(),
            ui.get_offer_joinable(),
            ui.get_more_recipients(),
            !ui.get_recipient().id.is_empty(),
            ui.get_recipient().withdraw,
            ui.get_can_repair(),
            ui.get_recovery_message() != "",
            ui.get_restoring(),
            ui.get_confirm_recovery(),
            ui.get_can_cancel_transfer(),
            ui.get_runtime_guide_open(),
            !ui.get_runtime_help().is_empty(),
            ui.get_launcher_can_check(),
            ui.get_launcher_can_apply(),
            ui.get_desktop_available() && !ui.get_desktop_launcher_action().is_empty(),
            ui.get_manage_open(),
            ui.get_manage_confirm(),
            ui.get_manage_allowed(),
            ui.get_manage_installed(),
            ui.get_launcher_update_available(),
            ui.get_launcher_mode() == 2,
            ui.get_install_open(),
            ui.get_install_can_confirm(),
            ui.get_first_install(),
            ui.get_picker_busy(),
            ui.get_other_folder(),
            ui.get_parent_input().is_empty(),
            ui.get_pc_check_open(),
            ui.get_pc_check_busy(),
            ui.get_pc_report_ready(),
            ui.get_pc_test_available(),
            ui.get_game_quality() == 1 && !ui.get_low_profile(),
            ui.get_launcher_auto_available(),
            ui.get_launcher_update_ready(),
            !ui.get_launch_diagnostic().is_empty(),
            ui.get_launch_log_available(),
            !ui.get_launch_alternative().is_empty(),
            ui.get_offline(),
            ui.get_offline_toggle_available(),
            ui.get_maintenance_cancel(),
            ui.get_maintenance_linux(),
            ui.get_maintenance_busy(),
            ui.get_has_pending_room(),
            ui.get_pending_room_ready(),
            !ui.get_room_link_input().is_empty(),
            ui.get_night_silence(),
            ui.get_sound_volume() > 0,
            ui.get_theme_contrast(),
            ui.get_runtime_help() == "Instalar Wine",
            !ui.get_refresh_wait().is_empty(),
            ui.get_device_download_busy(),
            ui.get_startup_game_action_enabled(),
            ui.get_startup_launcher_action_enabled(),
            ui.get_startup_launcher_in_app(),
            ui.get_launcher_offer_in_app(),
            ui.get_home_extras_open(),
        ];
        debug_assert!(flags.len() <= 72);
        let availability = flags
            .into_iter()
            .enumerate()
            .fold(0u128, |bits, (i, enabled)| bits | (u128::from(enabled) << i));
        // Three values from -1 to 6, disjoint from action-availability flags.
        let availability = availability
            | ((ui.get_nav_pin_1() + 1) as u128) << 72
            | ((ui.get_nav_pin_2() + 1) as u128) << 75
            | ((ui.get_nav_pin_3() + 1) as u128) << 78;
        let action = primary_action_id(ui);
        let key = (ui.get_page(), availability, nav.focus, action, confirm_glyph);
        if nav.hint_key == Some(key) {
            return;
        }
        let actions = page_actions(ui);
        if nav.focus.is_none() {
            nav.focus = actions.first().map(|a| a.0);
        } else if nav.focus == Some("Confirmar restauração") && !ui.get_confirm_recovery() {
            nav.focus = actions.iter().find(|a| a.0 == "Voltar de versão").map(|a| a.0);
        }
        // Keep focus on an available action and never run a newly substituted action
        // in response to the same confirm press.
        if !actions.iter().any(|a| Some(a.0) == nav.focus) {
            nav.focus = actions.first().map(|a| a.0);
        }
        nav.hint_key = Some((ui.get_page(), availability, nav.focus, action, confirm_glyph));
        let focus = nav.focus.map(action_focus_key).unwrap_or_default();
        if ui.get_pad_focus() != focus {
            ui.set_pad_focus(focus.into());
        }
        let help = if scrollable(ui) { "  ·  ←→ Rolar" } else { "" };
        match actions.iter().find(|a| Some(a.0) == nav.focus) {
            Some((label, _)) => {
                let label = if *label == "Mais atalhos" && ui.get_home_extras_open() { "Menos atalhos" } else { *label };
                format!("{bumper_glyph}  Abas · ↑↓  Ações · {confirm_glyph}  {label}{help}")
            }

            None => format!("{bumper_glyph}  Abas · ↑↓  Ações · {back_glyph}  Início"),
        }
    } else {
        nav.hint_key = None;
        nav.focus = None;
        if !ui.get_pad_focus().is_empty() { ui.set_pad_focus("".into()); }
        String::new()
    };
    if hint.as_str() != ui.get_controller_hint().as_str() {
        ui.set_controller_hint(hint.into());
    }
}

fn open_launcher_lock(anchor: &Path, restarting: bool) -> Result<install::LauncherLock> {
    let deadline = Instant::now() + Duration::from_secs(3);
    loop {
        match install::lock(anchor) {
            Ok(lock) => return Ok(lock),
            Err(error) if !restarting || Instant::now() >= deadline => return Err(error),
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}

fn offline_status(installed: bool) -> &'static str {
    if installed {
        "Modo offline. A busca por novas versões está pausada."
    } else {
        "Para instalar o jogo, desative o modo offline em Ferramentas."
    }
}

fn launcher_tick_interval(minimized: bool) -> Duration {
    Duration::from_millis(if minimized { 300 } else { 55 })
}

#[cfg(test)]
#[test]
fn minimized_tick_keeps_background_tasks_alive_without_foreground_cadence() {
    assert_eq!(launcher_tick_interval(false), Duration::from_millis(55));
    assert_eq!(launcher_tick_interval(true), Duration::from_millis(300));
}

fn main() -> Result<()> {
    run_launcher(|ui| ui.run())
}

fn run_launcher(run_window: impl FnOnce(&Launcher) -> Result<(), slint::PlatformError>) -> Result<()> {
    if std::env::args_os().nth(1).as_deref() == Some(std::ffi::OsStr::new("--block-index")) {
        return install::write_block_index(Path::new(&std::env::args_os().nth(2).context("informe o pacote")?));
    }
    #[cfg(windows)]
    if let Some(result) = costa_livre_launcher::pc_check::probe_child() {
        return Ok(result?);
    }
    #[cfg(windows)]
    if std::env::args_os().nth(1).is_some_and(|arg| arg == "--verify-launcher-update") {
        let mut args = std::env::args_os().skip(2);
        let version = args.next().and_then(|v| v.into_string().ok())
            .context("versão esperada ausente")?;
        anyhow::ensure!(args.next().is_none(), "argumentos de atualização inválidos");
        return distribution::verify_installed_launcher(&version);
    }
    let platform = Platform::current()?;
    if std::env::args().any(|a| a == "--launcher-version") {
        println!("{}", distribution::VERSION);
        return Ok(());
    }
    if std::env::args().any(|a| a == "--check-launcher-update") {
        match distribution::check_version()? {
            Some(v) => println!("Atualização do launcher disponível: {v}"),
            None => println!("Nenhuma atualização disponível para o launcher."),
        }
        return Ok(());
    }
    if std::env::args().any(|a| a == "--check-release") {
        match release::check(&release::client()?, true)? {
            Some(v) => println!(
                "{}: pacote {} selecionado ({:.0} MB)",
                v.tag,
                Platform::game_download()?.name(),
                v.size as f64 / 1e6
            ),
            None => println!(
                "Nenhum pacote {} publicado em {}.",
                Platform::game_download()?.name(),
                release::REPO
            ),
        }
        return Ok(());
    }
    let anchor = install::default_root();
    use costa_livre_launcher::invite_link as room_link;
    let uri = std::env::args().skip(1).find(|a| a.starts_with("costalivre2:"));
    let invite_error = uri.as_deref().and_then(|value| {
        room_link::Pending::parse(value, room_link::utc())
            .and_then(|invite| room_link::store(&anchor, &invite))
            .err()
            .map(|error| format!("Não consegui abrir o convite. {error}"))
    });
    let pending_room_link = room_link::load(&anchor);
    let restarting = std::env::args_os().skip(1).eq([std::ffi::OsString::from("--launcher-update-handoff")]);
    let native_trial = restarting && distribution::native_trial_pending();
    let anchor_lock = Arc::new(match open_launcher_lock(&anchor, restarting) {
        Ok(lock) => lock,
        // The first instance reads the same atomically replaced pending file.
        Err(_) if uri.is_some() => {
            if let Some(message) = &invite_error {
                let dialog = InviteError::new()?;
                dialog.set_detail(message.as_str().into());
                let close = dialog.as_weak();
                dialog.on_dismiss(move || {
                    if let Some(dialog) = close.upgrade() { let _ = dialog.hide(); }
                });
                dialog.run()?;
            }
            return Ok(());
        }
        Err(e) => return Err(e),
    });
    let Some(root) = select_library_with_recovery(&anchor)? else { return Ok(()); };
    let launcher_lock = if root == anchor { Arc::clone(&anchor_lock) } else { Arc::new(install::lock(&root)?) };
    #[cfg(target_os = "windows")]
    let _ = invites::set_desktop_identity();
    #[cfg(windows)]
    distribution::clean_setup_cache(restarting);
    let ui = Launcher::new().context("abrir interface Slint")?;
    ui.set_linux_host(platform == Platform::Linux);
    ui.set_platform_label(if platform == Platform::Linux { "Linux · nativo" } else { platform.name() }.into());
    let (prefs, preferences_warning) = read_preferences(&root);
    set_appearance(&ui, &prefs.appearance);
    if prefs.appearance.startup_sound {
        launcher_sound::play(launcher_sound::Cue::Startup, prefs.appearance.sound_volume, prefs.appearance.night_silence);
    }
    ui.set_beta(prefs.beta);
    ui.set_auto_update(prefs.auto);
    ui.set_invite_notifications(prefs.invite_notifications);
    ui.set_low_profile(prefs.low_profile);
    ui.set_game_quality(prefs.game_quality.clamp(0, 3));
    ui.set_quality_recommendation(game_quality::recommendation().into());
    ui.set_reduce_motion(prefs.reduce_motion);
    ui.set_launcher_version(distribution::VERSION.into());
    let launcher_update_supported = distribution::updates_supported();
    let update_error_file = root.join("launcher-update-error.txt");
    let previous_update_error = fs::read_to_string(&update_error_file).ok();
    if previous_update_error.is_some() { let _ = fs::remove_file(update_error_file); }
    ui.set_launcher_auto_available(launcher_update_supported);
    ui.set_background_downloads(prefs.background_downloads);
    ui.set_download_rate(prefs.download_rate.min(10240) as i32);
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
    let integrity_blocked = active.as_ref().is_some_and(|v|
        game_process::integrity::blocked(&root, v).unwrap_or(true));
    let (tx, rx) = mpsc::channel();
    let (history_tasks, history_queue) = mpsc::channel::<(PathBuf, Operation, Outcome, Option<String>)>();
    let history_events = tx.clone();
    std::thread::spawn(move || {
        for (folder, op, outcome, tag) in history_queue {
            let summary = match reliability::record_maintenance(&folder, op, outcome, tag.as_deref()) {
                Ok(()) => history_text(&folder),
                Err(err) => format!("Não consegui salvar o histórico. {err:#}"),
            };
            if history_events.send(Notification::HistoryDone(folder, summary)).is_err() { break; }
        }
    });
    let state = Rc::new(RefCell::new(Model {
        disk_snapshot: None,
        disk_probe_pending: false,
        disk_probe_after: Instant::now(),
        process_probe_revision: 0,
        process_verifying: false,
        compat_exit_first_idle: false,
        process_probe_notice: None,
        maintenance_history: history_text(&root),
        history_tasks,
        maintenance_cancellable: false,
        folder: root.clone(),
        pc_check_job: None,
        pc_check_summary: String::new(),
        pc_check_title: String::new(),
        pc_check_advice: String::new(),
        pc_check_video_block: String::new(),
        pc_check_video: String::new(),
        pc_check_ready: false,
        pc_check_revision: 0,
        pc_export_busy: false,
        pc_export_status: String::new(),
        quality_preview_pending: false,
        anchor,
        _anchor_lock: Arc::clone(&anchor_lock),
        maintenance_status: "Escolha uma ferramenta. Nenhuma operação é iniciada automaticamente aqui.".into(),
        exported_fingerprint: String::new(),
        recovery_pending: true,
        save_observation: None,
        launch_reference: None,
        launch_generation: 0,
        launch_diagnostic: None,
        pending_exit: None,
        active_transfer: None,
        transfer_key: None,
        republished_asset: None,
        allow_older_once: None,
        platform,
        active,
        integrity_blocked,
        remote: None,
        radar: None,
        prepared: None,
        recovery: None,
        missing_runtime: None,
        launcher_update: None,
        launcher_available: None,
        launcher_update_busy: false,
        startup_updates: startup_updates::StartupUpdates::new(!prefs.offline),
        launcher_update_supported,
        launcher_update_message: if let Some(error) = previous_update_error {
            format!("A atualização anterior falhou: {error}")
        } else if !launcher_update_supported {
            "Atualização automática indisponível nesta instalação. Consulte as versões oficiais.".into()
        } else {
            "Confira se há uma nova versão do launcher.".into()
        },
        desktop_action: distribution::desktop_mode(),
        desktop_status: String::new(),
        desktop_working: false,
        apply_launcher_on_exit: false,
        busy: if native_trial { Busy::Restoring } else { Busy::Idle },
        close_pending: false,
        launch_pending: false,
        report_baseline: String::new(),
        report_discard_until: None,
        message: String::new(),
        toast: None,
        install_offer: None,
        install_offer_space: None,
        initial_path: None,
        picker_epoch: 0,
        picker_busy: false,
        picker_notice: String::new(),
        install_checked_intact: false,
        progress: 0.0,
        child: None,
        measurement: None,
        launched_at: None,
        startup_noted: false,
        shortcut_after_install: false,
        available_beta: false,
        cancel: Arc::new(AtomicBool::new(false)),
        transfer_phase: Arc::new(AtomicU8::new(TRANSFER_OPEN)),
        launcher_lock,
        prefs,
        next_check: Instant::now(),
        release_failures: 0,
        catalog_request_invalidated: false,
        last_catalog: None,
        rate_limited_until: None,
        cooldown_seconds: 0,
        next_activation_probe: Instant::now(),
        next_progress_paint: Instant::now(),
        profile_error: None,
        release_diagnostic: None,
        hd_pack_working: false,
        hd_pack_status: String::new(),
        device_download_busy: false,
        device_download_generation: 0,
        device_download_status: String::new(),
        blocked_newer: None,
        auto_declined: None,
        install_retry_at: Instant::now(),
        install_retry_count: 0,
        install_retry_asset: None,
        rollback_until: None,
        room_link_notice: if pending_room_link.is_none() { invite_error.clone().unwrap_or_default() } else { String::new() },
        pending_room_link,
        room_link_revision: 0,
        room_link_support: None,
        social_channel: None,
        friends_loading: false,
        friends_helper: false,
        friends_cancel: None,
        friends_stale: false,
        friends_live_until: None,
        game_external: false,
        friends_status: "Abra o jogo e conecte ao menu Amigos. Depois clique em Sincronizar."
            .into(),
        friends: None,
        friends_epoch: 0,
        friends_revision: 0,
        painted_friends_revision: Default::default(),
        next_friends_refresh: Instant::now(),
        invite_tracker: invites::InviteTracker::default(),
        report_stage: reports::Stage::default(),
        invite_test_pending: false,
        invite_test_status: String::new(),
        report_browser_message: None,
    }));
    if let Some(message) = invite_error {
        state.borrow_mut().toast(message, true);
    }
    bind(&ui, &state, &tx);
    let _studio_timer = lab::bind(&ui, &state, &tx);
    #[cfg(test)]
    desktop_journey_tests::observe(&ui, &state, &tx);
    if uri.is_some() { ui.set_page(2); }
    let weak = ui.as_weak();
    let close_state = Rc::clone(&state);
    let close_view = ui.as_weak();
    ui.window().on_close_requested(move || {
        let mut model = close_state.borrow_mut();
        if let Some(ui) = close_view.upgrade() {
            let baseline = model.report_baseline.clone();
            if !model.close_pending && !accept_report_discard(&mut model.report_discard_until,
                &baseline, ui.get_report_draft().as_str(), ReportDiscard::Close, Instant::now())
            {
                drop(model);
                ui.set_page(5);
                ui.set_report_status("Rascunho editado. Para descartar, tente fechar novamente em até 20 s. Você também pode salvar a cópia.".into());
                return CloseRequestResponse::KeepWindowShown;
            }
        }
        if !model.launch_pending && !model.friends_loading && !matches!(model.busy, Busy::Downloading | Busy::Restoring) {
            return CloseRequestResponse::HideWindow;
        }
        model.close_pending = true;
        model.cancel_maintenance();
        if let Some(cancel) = &model.friends_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
        if model.busy == Busy::Downloading && claim_transfer(&model.transfer_phase, TRANSFER_CANCELLED) {
            model.cancel.store(true, Ordering::Relaxed);
        }
        model.message = "Fechando assim que a instalação ou restauração estiver segura…".into();
        if let Some(ui) = close_view.upgrade() { model.paint(&ui); }
        CloseRequestResponse::KeepWindowShown
    });
    let timer = Rc::new(Timer::default());
    let rate_control = Rc::downgrade(&timer);
    {
        let mut state = state.borrow_mut();
        let root = state.folder.clone();
        let sender = tx.clone();
        std::thread::spawn(move || {
            let _ = sender.send(Notification::Interrupted(reliability::check_interrupted_transfer(&root)));
        });
        if state.prefs.offline {
            state.launcher_update_message = "Modo offline: consulta do launcher pausada.".into();
            state.message = preferences_warning.clone()
                .unwrap_or_else(|| offline_status(state.active.is_some()).into());
        }
        state.check_launcher_catalog(tx.clone());
        // The game catalog already checks as soon as interrupted-transfer recovery finishes.
        // The startup prompt only presents verified catalog offers. It does not start downloads.
        state.paint(&ui);
    }
    let state_timer = Rc::clone(&state);
    let pad = RefCell::new(GamepadInput::new());
    let nav = RefCell::new(PadUi::default());
    let mut progress_dirty = false;
    let mut read_next_room_link = Instant::now();
    // The mailbox can be written by a second launcher process. Keep its cadence
    // without occupying the UI thread on a slow disk or rescanning per paint.
    let (room_requests, room_jobs) = mpsc::sync_channel::<(u64, RoomLinkBuild)>(1);
    let (room_results, room_scans) = mpsc::channel();
    let room_root = state.borrow().anchor.clone();
    let room_worker = std::thread::Builder::new().name("cl2-room-mailbox".into()).spawn(move || {
        for (revision, build) in room_jobs {
            if room_results.send(scan_room_link(&room_root, revision, build)).is_err() { break; }
        }
    }).is_ok();
    let mut room_poll_pending = false;
    let mut fit_desktop = true;
    let mut background_dirty = false;
    let mut prior_minimized = false;
    let mut next_visibility_probe = Instant::now();
    let mut awaiting_update_ack = restarting;
    let mut waiting_for_publication = native_trial;
    let update_trial_deadline = Instant::now() + Duration::from_secs(25);
    timer.start(TimerMode::Repeated, launcher_tick_interval(false), move || {
        if let Some(ui) = weak.upgrade() {
            // X11 may need a round trip. Wayland may not expose minimization at all.
            let minimized = if Instant::now() >= next_visibility_probe {
                next_visibility_probe = Instant::now() + Duration::from_millis(240);
                ui.window().with_winit_window(|window| window.is_minimized()).flatten().unwrap_or(false)
            } else { prior_minimized };
            let restored = prior_minimized && !minimized;
            if minimized != prior_minimized {
                prior_minimized = minimized;
                ui.set_host_minimized(minimized);
                if let Some(t) = rate_control.upgrade() {
                    t.set_interval(launcher_tick_interval(minimized));
                }
            }
            if std::mem::take(&mut awaiting_update_ack) {
                if let Err(err) = distribution::acknowledge_start() {
                    eprintln!("Falha ao confirmar a atualização: {err:#}");
                    let _ = ui.hide();
                    return;
                }
            }
            if waiting_for_publication {
                if distribution::native_trial_pending() {
                    if Instant::now() >= update_trial_deadline { let _ = ui.hide(); }
                    return;
                }
                waiting_for_publication = false;
                let mut model = state_timer.borrow_mut();
                model.busy = Busy::Idle;
                model.desktop_action = distribution::desktop_mode();
                model.paint(&ui);
            }
            if std::mem::take(&mut fit_desktop) && ui.get_launcher_mode() == 0 {
                let _ = ui.window().with_winit_window(|window| {
                    if window.is_maximized() || window.fullscreen().is_some() { return; }
                    let size = window.inner_size().to_logical::<f64>(window.scale_factor());
                    let (w, h) = size_for_monitor(window, (size.width, size.height), false);
                    if size.width > w + 0.5 || size.height > h + 0.5 {
                        let _ = window.request_inner_size(slint::winit_030::winit::dpi::LogicalSize::new(w, h));
                    }
                });
            }
            let mut model = state_timer.borrow_mut();
            if !ui.get_install_open() && let Some((asset, _, _)) = model.install_offer.take() {
                model.initial_path = None;
                model.picker_busy = false;
                model.picker_epoch = model.picker_epoch.wrapping_add(1);
                model.auto_declined = Some(asset);
            }
            let now = Instant::now();
            let mut changed = false;
            let mut mailbox = room_scans.try_recv().ok();
            if mailbox.is_some() { room_poll_pending = false; }
            if now >= read_next_room_link && !room_poll_pending {
                read_next_room_link = now + Duration::from_secs(1);
                let build = model.active.as_ref().and_then(|v| install::executable_path(&model.folder, v)
                    .ok().map(|exe| (v.tag.clone(), exe)));
                if room_worker {
                    room_poll_pending = room_requests.try_send((model.room_link_revision, build)).is_ok();
                } else {
                    mailbox = Some(scan_room_link(&model.anchor, model.room_link_revision, build));
                }
            }
            if let Some(scan) = mailbox.filter(|read| read.revision == model.room_link_revision) {
                if scan.invite != model.pending_room_link {
                    if scan.invite.is_some() { ui.set_page(2); let _ = ui.show(); }
                    model.room_link_notice = if scan.invite.is_none() && model.pending_room_link.as_ref()
                        .is_some_and(|link| link.expires <= room_link::utc()) {
                        "O convite expirou. Peça um link novo.".into()
                    } else { String::new() };
                    model.pending_room_link = scan.invite;
                    changed = true;
                }
                if scan.support != model.room_link_support {
                    model.room_link_support = scan.support;
                    changed = true;
                }
            }
            for event in rx.try_iter() {
                let event = match event {
                    Notification::QualityPreviews(context, previews) => {
                        model.quality_preview_pending = false;
                        if ui.get_quality_compare() {
                            if context != model.quality_preview_context() {
                                model.request_quality_previews(&ui, &tx);
                            } else {
                                ui.set_quality_previews_busy(false);
                                ui.set_quality_previews_available(previews.is_some());
                                if let Some([low, balanced, high]) = previews {
                                    ui.set_quality_preview_low(slint::Image::from_rgba8(low));
                                    ui.set_quality_preview_balanced(slint::Image::from_rgba8(balanced));
                                    ui.set_quality_preview_high(slint::Image::from_rgba8(high));
                                }
                            }
                        }
                        continue;
                    }
                    event => event,
                };
                match &event {
                    Notification::Progress(..) => progress_dirty = true,
                    Notification::DiskProbe(folder, revision, disk, profile) => {
                        let current = model.folder == *folder && model.process_probe_revision == *revision;
                        let profile_changed = profile.as_ref().is_some_and(|p| match p {
                            Ok(running) => *running != model.game_external || model.profile_error.is_some(),
                            Err(_) => true,
                        });
                        changed |= current && (model.disk_snapshot.as_ref() != Some(disk)
                            || profile_changed || model.process_verifying || model.pending_exit.is_some()
                            || model.process_probe_notice.is_some());
                    }
                    _ => changed = true,
                }
                model.handle(event, &tx);
                if ui.get_auto_update() != model.prefs.auto {
                    ui.set_auto_update(model.prefs.auto);
                }
                if let Some(message) = model.report_browser_message.take() {
                    ui.set_report_status(message.into());
                }
            }
            if model.close_pending && !model.launch_pending && !model.friends_loading
                && !matches!(model.busy, Busy::Downloading | Busy::Restoring) {
                let _ = ui.hide();
                return;
            }
            if progress_dirty && (changed || now >= model.next_progress_paint) {
                model.next_progress_paint = now + Duration::from_millis(140);
                progress_dirty = false;
                changed = true;
            }
            model.probe_disk(&tx, minimized);
            if !model.prefs.offline && !model.close_pending && (ui.get_page() == 2 || model.prefs.invite_notifications)
                && (model.game_running() || model.friends.as_ref().is_some_and(|v| v.live))
                && Instant::now() >= model.next_friends_refresh
                && !model.friends_loading
                && (model.busy != Busy::Downloading || model.game_running())
            {
                model.refresh_friends(tx.clone(), false);
                changed |= model.friends_loading;
            }
            let paint_needed = model.tick(&tx) || changed;
            if minimized {
                let _ = pad.borrow_mut().poll(false);
                background_dirty |= paint_needed;
            } else {
                if paint_needed || std::mem::take(&mut background_dirty) || restored {
                    background_dirty = false;
                    model.paint(&ui);
                }
                drop(model);
                poll_pad(&ui, &mut pad.borrow_mut(), &mut nav.borrow_mut());
            }
        }
    });
    if !ui.get_reduce_motion() && !ui.get_low_profile() && !ui.get_launcher_light() {
        ui.set_splash_visible(true);
        let splash_view = ui.as_weak();
        Timer::single_shot(Duration::from_millis(235), move || {
            if let Some(ui) = splash_view.upgrade() {
                ui.set_splash_visible(false);
            }
        });
    }
    run_window(&ui)?;
    drop(timer);
    drop(ui);
    let pending = {
        let mut m = state.borrow_mut();
        if m.busy == Busy::Downloading && claim_transfer(&m.transfer_phase, TRANSFER_CANCELLED) {
            m.cancel.store(true, Ordering::Relaxed);
        }
        m.cancel_pending_friends();
        if let Some((cancel, job)) = m.pc_check_job.take() {
            cancel.store(true, Ordering::Relaxed);
            let _ = job.join();
        }
        if m.apply_launcher_on_exit {
            let folder = m.folder.clone();
            m.launcher_update.take().map(|update| (folder, update))
        } else {
            None
        }
    };
    drop(state);
    drop(anchor_lock);
    if let Some((folder, update)) = pending {
        if let Err(e) = distribution::apply(update, &folder) {
            // Store only the error, never a token or signing key.
            let _ = fs::write(folder.join("launcher-update-error.txt"), format!("{e:#}"));
            return Err(e);
        }
    }
    Ok(())
}

#[cfg(test)]
mod transfer_tests {
    use super::*;

    #[test]
    fn a_postcommit_review_failure_keeps_the_selected_generation_in_the_error() {
        let dir = tempfile::tempdir().unwrap();
        let version: Installed = serde_json::from_value(serde_json::json!({
            "tag": "v2", "asset_id": 2, "directory": "second",
            "executable": "CostaLivre2.exe", "published": "", "inventory_version": 1
        })).unwrap();
        assert!(review_committed(dir.path(), version.clone(), || Ok(())).is_ok());
        let lost = review_committed(dir.path(), version.clone(), || anyhow::bail!("lease")).unwrap_err();
        assert!(lost.is::<ReviewPending>());
        fs::write(dir.path().join("confirmed-damage-v1.json"), b"{").unwrap();
        let err = review_committed(dir.path(), version, || Ok(())).unwrap_err();
        assert_eq!(err.downcast_ref::<ReviewPending>().unwrap().0.asset_id, 2);
        assert!(err.to_string().contains("foi aplicada"));
    }

    #[test]
    fn removes_unused_launcher_update_preference_but_keeps_game_auto_update() {
        let old: Preferences = serde_json::from_str(
            r#"{"beta":false,"auto":true,"auto_launcher_update":true}"#,
        ).unwrap();
        assert!(old.auto && old.paused_download.is_none());
        assert!(serde_json::to_value(old).unwrap().get("auto_launcher_update").is_none());
    }

    #[test]
    fn preference_read_error_never_turns_on_networking() {
        let root = tempfile::tempdir().unwrap();
        assert!(!read_preferences(root.path()).0.offline);
        fs::write(root.path().join("preferences.json"), b"{").unwrap();
        let (prefs, warning) = read_preferences(root.path());
        assert!(prefs.offline && warning.is_some());
    }

    #[test]
    fn disconnected_library_never_creates_another_profile() {
        let root = tempfile::tempdir().unwrap();
        let missing = root.path().join("missing-drive");
        fs::write(root.path().join("library-location.json"), serde_json::to_vec(&missing).unwrap()).unwrap();
        assert!(selected_library(root.path()).is_err());
        assert!(!missing.exists());
        assert!(root.path().join("library-location.json").is_file());
    }

    #[test]
    fn edited_draft_confirmation_is_scoped_to_action_text_and_deadline() {
        let now = Instant::now();
        let mut pending = None;
        assert!(!accept_report_discard(&mut pending, "base", "edit", ReportDiscard::Close, now));
        assert!(!accept_report_discard(&mut pending, "base", "edit", ReportDiscard::Recreate, now));
        assert!(!accept_report_discard(&mut pending, "base", "new edit", ReportDiscard::Recreate, now));
        let expired = now + Duration::from_secs(21);
        assert!(!accept_report_discard(&mut pending, "base", "new edit", ReportDiscard::Recreate, expired));
        assert!(accept_report_discard(&mut pending, "base", "new edit", ReportDiscard::Recreate, expired));
        assert!(pending.is_none());
    }

    #[test]
    fn only_cancellation_or_commit_can_claim_the_boundary() {
        let open = AtomicU8::new(TRANSFER_OPEN);
        assert!(claim_transfer(&open, TRANSFER_CANCELLED));
        assert!(!claim_transfer(&open, TRANSFER_COMMITTING));
        let open = AtomicU8::new(TRANSFER_OPEN);
        assert!(claim_transfer(&open, TRANSFER_PAUSED));
        assert!(!claim_transfer(&open, TRANSFER_COMMITTING));
        assert!(!claim_transfer(&open, TRANSFER_CANCELLED));
        let open = AtomicU8::new(TRANSFER_OPEN);
        assert!(claim_transfer(&open, TRANSFER_COMMITTING));
        assert!(!claim_transfer(&open, TRANSFER_CANCELLED));
        assert!(!claim_transfer(&open, TRANSFER_PAUSED));
    }

    #[test]
    fn intact_repair_cannot_report_success_after_cancellation_won_before_event_consumption() {
        let version: Installed = serde_json::from_str(
            r#"{"tag":"v1","asset_id":1,"directory":"fixture","executable":"CostaLivre2.exe","published":""}"#).unwrap();
        let phase = AtomicU8::new(TRANSFER_OPEN);
        assert!(claim_transfer(&phase, TRANSFER_CANCELLED));
        assert!(complete_intact_repair(&phase, version.clone()).is_err());
        let phase = AtomicU8::new(TRANSFER_OPEN);
        let (tx, rx) = mpsc::channel();
        tx.send(complete_intact_repair(&phase, version)).unwrap();
        // The completion exists but the UI has not processed its notification.
        assert!(!claim_transfer(&phase, TRANSFER_CANCELLED));
        assert!(rx.recv().unwrap().is_ok());
    }
}
