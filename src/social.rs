use crate::install::{self, Installed};
use anyhow::{Context, Result, anyhow, ensure};
use serde::Deserialize;
use std::{
    fs::{self, OpenOptions},
    io::Read,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    thread::sleep,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

mod channel;
pub use channel::{Action, Channel, MODES};

const MAX_BYTES: u64 = 350_000;
const SNAPSHOT_TTL: u64 = 45;

impl Friend {
    pub fn visible_presence(&self) -> (&str, bool) {
        let state = self.state.trim().to_lowercase();
        let activity = state.split_once('·').map_or(state.as_str(), |(name, _)| name.trim());
        if self.online && matches!(activity, "caos" | "chaos" | "futebol" | "football" | "em prova" | "racing"
            | "de lancha" | "boating" | "dirigindo" | "driving" | "explorando" | "exploring" | "em partida" | "in match") {
            return ("Jogando Costa Livre 2", true);
        }
        match state.as_str() {
            "offline" | "invisível" | "invisible" => ("Offline · último acesso indisponível", false),
            "away" | "ausente" => ("Ausente", true),
            "busy" | "ocupado" | "do not disturb" | "não perturbe" if self.online => ("Ocupado", true),
            "na sala" | "in room" if self.online => ("Em uma sala", true),
            "menu" | "no menu" if self.online => ("No menu", true),
            "jogando costa livre 2" | "playing costa livre 2" if self.online => ("Jogando Costa Livre 2", true),
            "desconhecido" | "unknown" => ("Presença não confirmada", false),
            _ if self.online => ("Online · atividade indisponível", true),
            _ => ("Presença não confirmada", false),
        }
    }
}
#[derive(Debug, Deserialize)]
pub struct Friend {
    pub name: String,
    pub state: String,
    pub online: bool,
    #[serde(default)]
    pub target: String,
    #[serde(default)]
    pub withdraw: bool,
}
#[derive(Clone, Debug, Deserialize)]
pub struct Invite {
    pub id: String,
    pub sender: String,
    pub room: String,
    #[serde(default)]
    pub expires: u64,
}
#[derive(Debug, Deserialize)]
pub struct Snapshot {
    schema: String,
    nonce: String,
    owner: String,
    status: String,
    utc: u64,
    pub friends: Vec<Friend>,
    #[serde(default)]
    pub invites: Vec<Invite>,
    #[serde(default)]
    pub live: bool,
    #[serde(default)]
    caller: String,
    #[serde(default)]
    mode: String,
    #[serde(default)]
    changing: bool,
    #[serde(default)]
    pub joinable: bool,
    #[serde(skip)]
    authorized: bool,
}
impl Snapshot {
    pub fn live_ttl(&self, now: u64) -> Option<Duration> {
        self.live.then(|| Duration::from_secs(SNAPSHOT_TTL.saturating_sub(now.saturating_sub(self.utc))))
    }

    pub fn owner_key(&self) -> &str {
        &self.owner
    }
    pub fn owner_suffix(&self) -> String {
        self.owner
            .chars()
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .take(6)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect()
    }
}

struct Request {
    stub: PathBuf,
    response: PathBuf,
    child: Option<Child>,
}

impl Request {
    fn create(folder: &Path, nonce: &str) -> Result<Self> {
        let stub = folder.join(format!("{nonce}.req"));
        let response = folder.join(format!("{nonce}.json"));
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        // Only install the cleanup guard after owning this request file.
        drop(opts.open(&stub)?);
        Ok(Self { stub, response, child: None })
    }
}

impl Drop for Request {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.stub);
        if let Some(p) = &mut self.child {
            // This can only refer to the short-lived child this request created.
            if !p.try_wait().is_ok_and(|s| s.is_some()) {
                let _ = p.kill();
            }
            let _ = p.wait();
        }
        // Reap our helper before removing its result so a late write can't
        // immediately recreate this response.
        let _ = fs::remove_file(&self.response);
        let _ = fs::remove_file(self.response.with_extension("proof"));
    }
}

fn decode(data: &[u8], nonce: &str, utc: u64) -> Result<Snapshot> {
    let mut snap: Snapshot = serde_json::from_slice(data)?;
    ensure!(
        snap.schema == "cl2-friends-v1"
            && snap.nonce == nonce
            && snap.utc <= utc.saturating_add(2)
            && utc.saturating_sub(snap.utc) < SNAPSHOT_TTL
            && snap.friends.len() <= 300,
        "resposta inválida ou antiga"
    );
    match snap.status.as_str() {
        "open_game" => {
            return Err(anyhow!(
                "Abra o jogo e conecte no menu Amigos pelo menos uma vez."
            ));
        }
        "unavailable" => {
            return Err(anyhow!(
                "O Unity Friends não respondeu. Tente novamente pelo menu Amigos do jogo."
            ));
        }
        "ok" => ensure!(
            !snap.owner.is_empty()
                && snap.owner.len() <= 640
                && !snap.owner.chars().any(|c| c.is_control()),
            "conta Unity ausente"
        ),
        _ => return Err(anyhow!("protocolo de amigos incompatível")),
    }
    snap.invites.truncate(24);
    snap.invites
        .retain(|i| i.id.len() == 64 && i.id.bytes().all(|b| b.is_ascii_hexdigit())
            && (i.expires == 0 || (i.expires > utc && i.expires <= utc.saturating_add(330))));
    for i in &mut snap.invites {
        i.sender = i
            .sender
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect();
        i.room = i
            .room
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect();
    }
    if !snap.live {
        snap.invites.clear();
    }
    for friend in &mut snap.friends {
        friend.name = friend
            .name
            .chars()
            .filter(|c| !c.is_control())
            .take(80)
            .collect();
        friend.state = friend
            .state
            .chars()
            .filter(|c| !c.is_control())
            .take(90)
            .collect();
    }
    snap.friends
        .sort_by_cached_key(|friend| (!friend.visible_presence().1, friend.name.to_lowercase()));
    Ok(snap)
}

pub fn refresh(
    root: &Path,
    installed: Option<&Installed>,
    in_game: bool,
    allow_helper: bool,
    cancel: &AtomicBool,
) -> Result<Snapshot> {
    refresh_with_channel(root, installed, in_game, allow_helper, cancel, None)
}

fn bridge_folder(root: &Path, installed: Option<&Installed>, in_game: bool) -> Result<PathBuf> {
    crate::release::Platform::current()?;
    #[cfg(not(target_os = "linux"))]
    let _ = (root, installed, in_game);
    #[cfg(target_os = "linux")]
    let bridge_root = if installed.is_some_and(|v| crate::compat::uses_compat(&v.executable)) {
        ensure!(in_game, "Abra o jogo pelo launcher para sincronizar Amigos no Linux.");
        crate::compat::linux::profile_path(root, "AppData/Local/CostaLivre2Launcher")?
            .context("Abra Online → Amigos no jogo e tente sincronizar novamente.")?
    } else {
        native_bridge_root()
    };
    #[cfg(not(target_os = "linux"))]
    let bridge_root = native_bridge_root();
    let folder = bridge_root.join("social");
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        match fs::DirBuilder::new().mode(0o700).create(&folder) {
            Ok(()) => (),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    }
    #[cfg(not(unix))]
    fs::create_dir_all(&folder)?;
    for p in [bridge_root.as_path(), folder.as_path()] {
        let m = fs::symlink_metadata(p)?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            ensure!(
                m.file_attributes() & 0x400 == 0,
                "Pasta de sincronização redirecionada."
            );
        }
        ensure!(
            !m.file_type().is_symlink(),
            "Pasta de sincronização redirecionada."
        );
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&folder, fs::Permissions::from_mode(0o700))?;
    }
    Ok(folder)
}

pub fn refresh_with_channel(
    root: &Path,
    installed: Option<&Installed>,
    in_game: bool,
    allow_helper: bool,
    cancel: &AtomicBool,
    channel: Option<&Channel>,
) -> Result<Snapshot> {
    ensure!(!cancel.load(Ordering::Relaxed), "sincronização cancelada");
    let folder = bridge_folder(root, installed, in_game)?;
    clean_stale_requests(&folder);
    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|e| anyhow!("não consegui gerar um pedido local: {e}"))?;
    let nonce = hex::encode(random);
    let mut request = Request::create(&folder, &nonce)?;
    let now = Instant::now();
    let deadline = now + Duration::from_secs(20);
    let mut evaluated_helper = false;
    while Instant::now() < deadline {
        ensure!(!cancel.load(Ordering::Relaxed), "sincronização cancelada");
        if request.response.is_file() {
            let metadata = fs::symlink_metadata(&request.response)?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                ensure!(
                    metadata.file_attributes() & 0x400 == 0,
                    "Resposta redirecionada."
                );
            }
            ensure!(
                metadata.is_file() && metadata.len() <= MAX_BYTES,
                "resposta de amigos acima do limite"
            );
            let mut bytes = Vec::new();
            fs::File::open(&request.response)?
                .take(MAX_BYTES + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() as u64 <= MAX_BYTES,
                "resposta de amigos acima do limite"
            );
            let utc = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
            let mut snapshot = decode(&bytes, &nonce, utc)?;
            snapshot.authorized = in_game && channel.is_some_and(|key| {
                key.authenticate(&snapshot, &bytes, &request.response.with_extension("proof")).is_ok()
            });
            ensure!(!cancel.load(Ordering::Relaxed), "sincronização cancelada");
            return Ok(snapshot);
        }
        if let Some(child) = request.child.as_mut()
            && let Some(status) = child.try_wait().context("não consegui consultar o leitor de amigos")?
            && !request.response.is_file()
        {
            return Err(anyhow!("o leitor de amigos encerrou sem resposta ({status})"));
        }
        if !evaluated_helper
            && now.elapsed() >= Duration::from_secs(4)
            && !in_game
            && !crate::game_process::profile::probe(root)?
        {
            evaluated_helper = true;
            if !allow_helper {
                return Err(anyhow!(
                    "Abra o jogo ou clique em Sincronizar para atualizar a lista."
                ));
            }
            let v = installed
                .context("Instale uma versão compatível e abra o jogo para sincronizar.")?;
            crate::game_process::integrity::ensure_launchable(root, v)?;
            let exe = install::executable_path(root, v)?;
            ensure!(
                install::valid_local_unity_player(&exe),
                "Instalação do jogo incompleta."
            );
            let game_dir = exe.parent().context("Pasta do jogo inválida.")?;
            let marker = fs::File::open(folder.join("companion-path.txt"))
                .context("Abra esta versão do jogo uma vez e sincronize pela aba Amigos.")?;
            let mut path = String::new();
            marker.take(8_192).read_to_string(&mut path)?;
            // Older builds could ignore companion arguments. Only
            // allow a helper after this exact installed directory announced protocol support.
            ensure!(
                fs::canonicalize(&path)
                    .ok()
                    .is_some_and(|p| fs::canonicalize(game_dir).is_ok_and(|g| p == g)),
                "Abra esta versão do jogo uma vez e sincronize pela aba Amigos."
            );
            let mut command = Command::new(&exe);
            command
                .current_dir(game_dir)
                .args([
                    "-batchmode",
                    "-nographics",
                    "-logFile",
                    "-",
                    "--cl2-friends",
                    &nonce,
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x0800_0000);
            }
            ensure!(!cancel.load(Ordering::Relaxed), "sincronização cancelada");
            request.child = Some(
                command
                    .spawn()
                    .context("Não consegui iniciar o leitor de amigos.")?,
            );
        }
        sleep(Duration::from_millis(125));
    }
    Err(anyhow!(
        "Sem resposta do jogo. Abra a versão mais recente e tente sincronizar de novo."
    ))
}

fn native_bridge_root() -> PathBuf { crate::game_process::profile::anchor() }

fn clean_stale_requests(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let managed = path
            .file_stem()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.len() == 32 && n.bytes().all(|b| b.is_ascii_hexdigit()))
            && matches!(
                path.extension().and_then(|n| n.to_str()),
                Some("req" | "json" | "tmp" | "proof" | "act" | "ack")
            );
        if managed
            && fs::symlink_metadata(&path).ok().is_some_and(|meta| {
                meta.is_file()
                    && meta
                        .modified()
                        .ok()
                        .and_then(|t| t.elapsed().ok())
                        .is_some_and(|age| age > Duration::from_secs(300))
            })
        {
            let _ = fs::remove_file(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_ipc_is_at_the_stable_anchor_not_the_selected_package_library() {
        let relocated = tempfile::tempdir().unwrap();
        assert_eq!(native_bridge_root(), crate::game_process::profile::anchor());
        assert_ne!(native_bridge_root(), relocated.path());
    }
    #[test]
    fn filters_stale_or_wrong_nonce_and_keeps_real_empty_distinct_from_error() {
        let raw = br#"{"schema":"cl2-friends-v1","nonce":"abc","owner":"player123","status":"ok","utc":200,"friends":[]}"#;
        assert!(decode(raw, "abc", 210).unwrap().friends.is_empty());
        assert!(decode(raw, "wrong", 210).is_err());
        assert!(decode(raw, "abc", 246).is_err());
        let error = br#"{"schema":"cl2-friends-v1","nonce":"abc","owner":"","status":"open_game","utc":200,"friends":[]}"#;
        assert!(decode(error, "abc", 210).is_err());
    }
    #[test]
    fn request_collision_preserves_the_existing_files() {
        let directory = tempfile::tempdir().unwrap();
        let folder = directory.path();
        let stub = folder.join("existing.req");
        let response = folder.join("existing.json");
        fs::write(&stub, b"keep stub").unwrap();
        fs::write(&response, b"keep response").unwrap();
        assert!(Request::create(folder, "existing").is_err());
        assert_eq!(fs::read(stub).unwrap(), b"keep stub");
        assert_eq!(fs::read(response).unwrap(), b"keep response");

        let request = Request::create(folder, "owned").unwrap();
        fs::write(&request.response, b"owned response").unwrap();
        drop(request);
        assert!(!folder.join("owned.req").exists());
        assert!(!folder.join("owned.json").exists());
    }

    #[test]
    fn cancelled_refresh_creates_no_social_directory() {
        let directory = tempfile::tempdir().unwrap();
        let error = refresh(directory.path(), None, false, true, &AtomicBool::new(true))
            .unwrap_err();
        assert!(error.to_string().contains("cancelada"));
        assert!(!directory.path().join("social").exists());
    }

    #[test]
    fn real_status_is_read_without_overwriting_presence() {
        let raw = br#"{"schema":"cl2-friends-v1","nonce":"abc","owner":"player123","status":"ok","utc":200,"friends":[{"name":"B","state":"Offline","online":false},{"name":"A","state":"Santa Luz","online":true}]}"#;
        let snap = decode(raw, "abc", 200).unwrap();
        assert_eq!(snap.owner_suffix(), "yer123");
        assert_eq!(snap.friends[0].state, "Santa Luz");
        assert!(snap.friends[0].online);
    }
}

#[cfg(test)]
mod presence_regressions {
    use super::*;
    #[test]
    fn recognized_presence_is_not_replaced_by_a_false_legacy_online_flag() {
        let mut friend = Friend { name: "Jogador".into(), state: "Ausente".into(), online: false, target: String::new(), withdraw: false };
        assert_eq!(friend.visible_presence(), ("Ausente", true));
        friend.online = true;
        friend.state = "INVISÍVEL".into();
        assert!(!friend.visible_presence().1);
        friend.state = "Ocupado".into();
        assert_eq!(friend.visible_presence(), ("Ocupado", true));
        friend.state = "Dirigindo · 2 vagas".into();
        assert_eq!(friend.visible_presence(), ("Jogando Costa Livre 2", true));
        friend.state = "Room name that must not be displayed as trusted presence".into();
        assert_eq!(friend.visible_presence(), ("Online · atividade indisponível", true));
        friend.online = false;
        assert_eq!(friend.visible_presence(), ("Presença não confirmada", false));
    }
    #[test]
    fn presence_ttl_cannot_be_extended_by_a_future_timestamp() {
        let mut snapshot = Snapshot { schema: String::new(), nonce: String::new(), owner: String::new(),
            status: String::new(), utc: 100, friends: vec![], invites: vec![], live: true,
            caller: String::new(), mode: String::new(), changing: false, authorized: false, joinable: false };
        assert_eq!(snapshot.live_ttl(98), Some(Duration::from_secs(45)));
        assert_eq!(snapshot.live_ttl(144), Some(Duration::from_secs(1)));
        assert_eq!(snapshot.live_ttl(145), Some(Duration::ZERO));
        snapshot.live = false;
        assert_eq!(snapshot.live_ttl(100), None);
    }
}
