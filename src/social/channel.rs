//! Authenticated, short-lived local IPC. The player keeps its Unity credentials
//! and room codes; the session key is never written in the game arguments or files.
//! This isolates launch sessions, not a malicious process with control of this OS user.
use super::{Installed, Snapshot, bridge_folder};
use anyhow::{Context, Result, anyhow, ensure};
use ring::hmac;
use std::{
    fs,
    io::{Read, Write},
    path::Path,
    process::Command,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

pub struct Channel([u8; 32]);

pub const MODES: [&str; 5] = ["auto", "online", "away", "busy", "invisible"];

fn hex_id(id: &str) -> bool {
    id.len() == 64
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn bounded_read(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let meta = fs::symlink_metadata(path)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        ensure!(
            meta.file_attributes() & 0x400 == 0,
            "Resposta redirecionada."
        );
    }
    ensure!(meta.is_file() && meta.len() <= limit, "Resposta inválida.");
    let mut bytes = vec![];
    fs::File::open(path)?
        .take(limit + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "Resposta inválida.");
    Ok(bytes)
}

impl Channel {
    pub fn generate() -> Result<Self> {
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes)
            .map_err(|_| anyhow!("Não consegui iniciar o canal de Amigos."))?;
        Ok(Self(bytes))
    }
    pub(crate) fn bind(&self, cmd: &mut Command) {
        cmd.env("CL2_SOCIAL_CHANNEL_V1", hex::encode(self.0));
    }
    fn key(&self) -> hmac::Key {
        hmac::Key::new(hmac::HMAC_SHA256, &self.0)
    }

    fn sign(&self, bytes: &[u8]) -> String {
        hex::encode(hmac::sign(&self.key(), bytes).as_ref())
    }
    fn verify(&self, bytes: &[u8], proof: &[u8]) -> Result<()> {
        let signature = hex::decode(proof)?;
        hmac::verify(&self.key(), bytes, &signature)
            .map_err(|_| anyhow!("Não consegui confirmar a origem da resposta."))
    }
    pub(super) fn authenticate(
        &self,
        snapshot: &Snapshot,
        data: &[u8],
        proof: &Path,
    ) -> Result<()> {
        ensure!(
            snapshot.live && hex_id(&snapshot.caller) && MODES.contains(&snapshot.mode.as_str()),
            "Jogo sem controles ao vivo."
        );
        self.verify(
            format!("owner\n{}", snapshot.owner).as_bytes(),
            snapshot.caller.as_bytes(),
        )?;
        let proof = bounded_read(proof, 64)?;
        self.verify(&[b"cl2-snapshot-v1\n".as_slice(), data].concat(), &proof)
    }

    fn request(&self, nonce: &str, utc: u64, command: &Action) -> String {
        let message = format!(
            "cl2-action-v1\n{nonce}\n{utc}\n{}\n{}\n{}",
            command.caller, command.verb, command.target
        );
        format!("{message}\n{}", self.sign(message.as_bytes()))
    }

    fn receipt(&self, nonce: &str, data: &[u8]) -> Result<&'static str> {
        let value = std::str::from_utf8(data)?;
        let (message, proof) = value.rsplit_once('\n').context("Resposta incompleta.")?;
        self.verify(message.as_bytes(), proof.as_bytes())?;
        let status = message
            .strip_prefix(&format!("cl2-ack-v1\n{nonce}\n"))
            .context("Resposta de outra ação.")?;
        match status {
            "queued" => {
                Ok("Alteração recebida pelo jogo. Aguardando confirmação do Unity Friends.")
            }
            "sent" => Ok("Convite enviado ao Unity Friends. Entrega ainda não confirmada."),
            "cancel_sent" => {
                Ok("Retirada enviada. Não revoga o código da sala nem alcança versões antigas.")
            }
            "dismissed" => Ok("Convite recusado neste jogo."),
            "joining" => {
                Ok("Entrada solicitada. Confira a sala e eventuais pedidos de senha no jogo.")
            }
            "expired" => Err(anyhow!("O convite expirou ou não está mais disponível.")),
            "menu" => Err(anyhow!(
                "Abra o menu Online do jogo e escolha um nome antes de entrar."
            )),
            "unavailable" => Err(anyhow!(
                "Sala indisponível ou sem vagas. Sincronize novamente."
            )),
            "unconfirmed" => Err(anyhow!(
                "O serviço não confirmou a operação. Confira no jogo antes de repetir."
            )),
            "limited" => Err(anyhow!("Muitas ações. Aguarde alguns segundos.")),
            _ => Err(anyhow!(
                "O jogo recusou a ação. Sincronize e tente novamente."
            )),
        }
    }

    fn exchange(
        &self,
        folder: &Path,
        command: Action,
        cancel: &AtomicBool,
    ) -> Result<&'static str> {
        ensure!(!cancel.load(Ordering::Relaxed), "Operação cancelada.");
        let now = crate::invite_link::utc();
        ensure!(
            now < command.until,
            "A lista expirou. Sincronize novamente."
        );
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| anyhow!("Falha ao preparar a operação."))?;
        let nonce = hex::encode(bytes);
        let path = folder.join(format!("{nonce}.act"));
        let ack = folder.join(format!("{nonce}.ack"));
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        file.write_all(self.request(&nonce, now, &command).as_bytes())?;
        file.flush()?;
        ensure!(!cancel.load(Ordering::Relaxed), "Operação cancelada.");
        // Publish only complete requests and never replace an existing file.
        let _request = file.into_temp_path().persist_noclobber(&path)?;
        struct Cleanup<'a>(&'a Path, &'a Path);
        impl Drop for Cleanup<'_> {
            fn drop(&mut self) {
                let _ = fs::remove_file(self.0);
                let _ = fs::remove_file(self.1);
            }
        }
        let _clean = Cleanup(&path, &ack);
        let deadline = Instant::now() + Duration::from_secs(12);
        while Instant::now() < deadline {
            ensure!(!cancel.load(Ordering::Relaxed), "Operação cancelada.");
            if ack.is_file() {
                return self.receipt(&nonce, &bounded_read(&ack, 256)?);
            }
            std::thread::sleep(Duration::from_millis(120));
        }
        Err(anyhow!(
            "Sem confirmação. Confira o jogo antes de tentar de novo."
        ))
    }

    pub fn send(
        &self,
        root: &Path,
        installed: &Installed,
        command: Action,
        cancel: &AtomicBool,
    ) -> Result<&'static str> {
        let folder = bridge_folder(root, Some(installed), true)?;
        self.exchange(&folder, command, cancel)
    }
}

pub struct Action {
    caller: String,
    verb: String,
    target: String,
    until: u64,
}

impl Snapshot {
    pub fn presence(&self) -> Option<(i32, bool)> {
        if !self.authorized {
            return None;
        }
        MODES
            .iter()
            .position(|x| *x == self.mode)
            .map(|x| (x as i32, self.changing))
    }
    pub fn action(&self, verb: &str, target: &str, now: u64) -> Result<Action> {
        let mut until = self.utc.saturating_add(super::SNAPSHOT_TTL);
        ensure!(
            self.authorized && self.live && now < until && self.utc <= now.saturating_add(2),
            "Sincronize o jogo antes da ação."
        );
        let allowed = match verb {
            "presence" => MODES.contains(&target),
            "send" | "cancel" if hex_id(target) => self
                .friends
                .iter()
                .any(|f| f.target == target && f.withdraw == (verb == "cancel")),
            "accept" | "decline" if hex_id(target) => self.invites.iter().any(|i| {
                if i.id != target || i.expires <= now || (verb == "accept" && !self.joinable) {
                    return false;
                }
                until = until.min(i.expires);
                true
            }),
            _ => false,
        };
        ensure!(allowed, "Ação indisponível.");
        Ok(Action {
            caller: self.caller.clone(),
            verb: verb.to_owned(),
            target: target.to_owned(),
            until,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn snapshot(ch: &Channel, folder: &Path, now: u64) -> Snapshot {
        let msg = json!({"schema":"cl2-friends-v1","nonce":"abc","status":"ok","owner":"xyz","utc":now,"live":true,
            "friends":[],"caller":ch.sign(b"owner\nxyz"),"mode":"invisible","changing":false});
        let data = serde_json::to_vec(&msg).unwrap();
        let proof = folder.join("abc.proof");
        fs::write(
            &proof,
            ch.sign(&[b"cl2-snapshot-v1\n".as_slice(), &data].concat()),
        )
        .unwrap();
        let mut s = crate::social::decode(&data, "abc", now).unwrap();
        assert!(s.presence().is_none());
        assert!(ch.authenticate(&s, &data, &proof).is_ok());
        assert!(Channel([1; 32]).authenticate(&s, &data, &proof).is_err());
        assert!(
            ch.authenticate(&s, &data[..data.len() - 1], &proof)
                .is_err()
        );
        s.authorized = true;
        s
    }

    #[test]
    fn requires_signed_live_snapshot_and_pinned_modes() {
        let ch = Channel([9; 32]);
        let dir = tempfile::tempdir().unwrap();
        let s = snapshot(&ch, dir.path(), 200);
        assert_eq!(s.presence(), Some((4, false)));
        for mode in MODES {
            assert!(s.action("presence", mode, 201).is_ok());
        }
        assert!(s.action("presence", "online\nfoo", 201).is_err());
        assert!(s.action("presence", "online", 245).is_err());
        assert!(s.action("write", "online", 201).is_err());
    }

    #[test]
    fn actions_are_bound_to_origin_kind_and_live_deadline() {
        let dir = tempfile::tempdir().unwrap();
        let ch = Channel([9; 32]);
        let mut s = snapshot(&ch, dir.path(), 200);
        let handle = "e".repeat(64);
        let id = "1".repeat(64);
        s.friends.push(crate::social::Friend {
            name: "Ana".into(),
            state: "Online".into(),
            online: true,
            target: handle.clone(),
            withdraw: false,
        });
        s.invites.push(crate::social::Invite {
            id: id.clone(),
            sender: "Bia".into(),
            room: "Luz".into(),
            expires: 215,
        });
        assert!(s.action("send", &handle, 201).is_ok());
        assert!(s.action("cancel", &handle, 201).is_err());
        s.friends[0].withdraw = true;
        assert!(s.action("send", &handle, 201).is_err());
        assert!(s.action("cancel", &handle, 201).is_ok());
        assert!(s.action("send", &id, 201).is_err());
        assert!(s.action("decline", &id, 201).is_ok());
        assert!(s.action("accept", &id, 201).is_err());
        s.joinable = true;
        assert_eq!(s.action("accept", &id, 201).unwrap().until, 215);
        assert!(s.action("accept", &id, 215).is_err());
        assert!(s.action("decline", &id, 215).is_err());
        s.authorized = false;
        assert!(s.action("decline", &id, 201).is_err());
        assert!(s.action("cancel", &handle, 201).is_err());
    }
    #[test]
    fn ack_is_specific_to_session_and_request() {
        let ch = Channel([9; 32]);
        let message = "cl2-ack-v1\nabc\nqueued";
        let ack = format!("{message}\n{}", ch.sign(message.as_bytes()));
        assert!(ch.receipt("abc", ack.as_bytes()).is_ok());
        assert!(ch.receipt("def", ack.as_bytes()).is_err());
        assert!(
            ch.receipt("abc", ack.replace("queued", "other").as_bytes())
                .is_err()
        );
        assert!(Channel([2; 32]).receipt("abc", ack.as_bytes()).is_err());
    }

    #[test]
    fn same_wire_vector_as_unity_network_smoke() {
        let ch = Channel([9; 32]);
        let nonce = "0123456789abcdef0123456789abcdef";
        let cmd = Action {
            caller: ch.sign(b"owner\nxyz"),
            verb: "presence".into(),
            target: "away".into(),
            until: 245,
        };
        assert_eq!(
            ch.request(nonce, 200, &cmd),
            format!(
                "cl2-action-v1\n{nonce}\n200\n2b6573e05187d7f9270d6b59613701c3782c1a0512c60e16a021c95f88fbe7ae\npresence\naway\n8215cda1a4aef9aa30b709d0a48dfff65e23c7237fa533dffb3b9951a2d8aa54"
            )
        );
        assert!(ch.receipt(nonce,format!("cl2-ack-v1\n{nonce}\nqueued\n933dc858b9f52b18e7c64c634f9d5556e4c0838954cd2bc430f55a58152827f4").as_bytes()).is_ok());
    }

    #[test]
    fn roundtrip_and_cleanup() {
        let ch = Channel([9; 32]);
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path();
        let utc = crate::invite_link::utc();
        let s = snapshot(&ch, folder, utc);
        let command = s.action("presence", "away", utc).unwrap();
        std::thread::scope(|scope| {
            let consumer = scope.spawn(|| {
                let end = Instant::now() + Duration::from_secs(3);
                while Instant::now() < end {
                    for f in folder.read_dir().unwrap().flatten() {
                        let path = f.path();
                        if path.extension().is_none_or(|x| x != "act") {
                            continue;
                        }
                        let text = fs::read_to_string(&path).unwrap();
                        let (msg, sig) = text.rsplit_once('\n').unwrap();
                        ch.verify(msg.as_bytes(), sig.as_bytes()).unwrap();
                        let nonce = path.file_stem().unwrap().to_str().unwrap();
                        assert!(msg.starts_with(&format!("cl2-action-v1\n{nonce}\n")));
                        assert!(msg.ends_with("\npresence\naway"));
                        let response = format!("cl2-ack-v1\n{nonce}\nqueued");
                        fs::write(
                            folder.join("incoming.tmp"),
                            format!("{response}\n{}", ch.sign(response.as_bytes())),
                        )
                        .unwrap();
                        fs::rename(folder.join("incoming.tmp"), path.with_extension("ack"))
                            .unwrap();
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
                panic!("request did not arrive");
            });
            assert!(
                ch.exchange(folder, command, &AtomicBool::new(false))
                    .is_ok()
            );
            consumer.join().unwrap();
        });
        assert!(
            folder
                .read_dir()
                .unwrap()
                .flatten()
                .all(|f| f.path().extension().unwrap() == "proof")
        );
    }
}
