//! Progress-only projection of CostaPreferencias-v1. Never copy the mixed
//! container verbatim: it also contains names, relay addresses and preferences.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Data { versao: i32, valores: Vec<Value> }

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Value {
    chave: String,
    tipo: i32,
    #[serde(default)]
    inteiro: i32,
    #[serde(default)]
    numero: f64,
    #[serde(default)]
    texto: Option<String>,
}

fn slot_key(key: &str) -> &str {
    key.strip_prefix("CostaSlot2.").or_else(|| key.strip_prefix("CostaSlot3.")).unwrap_or(key)
}

fn indexed(key: &str, prefix: &str, max: usize) -> bool {
    key.strip_prefix(prefix).is_some_and(|s| !s.is_empty() && s.len() <= 2
        && s.bytes().all(|b| b.is_ascii_digit()) && s.parse::<usize>().is_ok_and(|n| n < max))
}

fn integer_progress(key: &str) -> bool {
    let key = slot_key(key);
    matches!(key, "CostaProgress.XP" | "CostaProgress.Perks" | "CostaCredits" |
        "CostaArsenal" | "CostaOwned" | "CostaCompleted" | "CostaPortPaid" |
        "CostaBest_Basket" | "CostaBest_Fish" | "CostaBest_Arcade" | "CostaBest_Gym" |
        "CostaBest_Drift" | "CostaParkourPremiosPendentes-v1" | "CostaNaufragioConcluido" |
        "CostaNomeDoClube" | "CostaCorDoClube" | "CostaAgendaDoClube")
        || indexed(key, "CostaCityRep_", 4) || indexed(key, "CostaSecret_", 12)
        || key == "CostaCinematic.SantaLuzArrival"
        || key.strip_prefix("CostaAch.").is_some_and(|id| matches!(id,
            "RobberyCount" | "first_robbery" | "escape_3star" | "10_robberies" |
            "first_kill" | "50k_cash" | "max_wanted" | "buy_car" | "finish_campaign" |
            "survive_siege" | "nitro_master"))
}

fn parkour_key(key: &str) -> bool {
    key.strip_prefix("CostaParkourRecord-v1-").and_then(|s| s.split_once('-'))
        .is_some_and(|(city, hash)| city.len() == 1 && city.bytes().all(|b| b.is_ascii_digit())
            && hash.len() == 8 && hash.bytes().all(|b| b.is_ascii_hexdigit()))
}

fn string_progress(key: &str, text: &str) -> bool {
    let key = slot_key(key);
    if key == "CostaBag" {
        return text.len() <= 64 && (text.is_empty() || text.split(',').count() <= 11
            && text.split(',').all(|s| s.parse::<u8>().is_ok_and(|n| n <= 10)));
    }
    if parkour_key(key) {
        return text.len() <= 4096 && (text.is_empty() || text.split(';').count() <= 128
            && text.split(';').all(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
                && s.parse::<u32>().is_ok_and(|n| n > 0)));
    }
    if key == "CostaMapVisits-v1" {
        return text.len() <= 64 * 1024 && (text.is_empty() || text.split(';').count() <= 1024
            && text.split(';').all(|pin| pin.split(':').count() == 4
                && pin.split(':').all(|n| n.parse::<i32>().is_ok())));
    }
    if matches!(key, "CriacaoMissao-v1-0" | "CriacaoMissao-v1-1" | "CriacaoMissao-v1-2" | "CriacaoMissao-v1-3") {
        return super::creative::mission(text);
    }
    false
}

/// Preserve the original generation/revision but seal a NEW checksum over the
/// progress-only JSON. Restoring these .0/.1 files uses the game's normal reader.
#[cfg(test)]
pub(super) fn sanitize(bytes: &[u8]) -> Result<Vec<u8>> {
    let revision: [u8; 8] = bytes.get(..8)
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| anyhow::anyhow!("revisão das preferências inválida"))?;
    let payload = super::transaction_payload(bytes)
        .ok_or_else(|| anyhow::anyhow!("preferências corrompidas; backup não publicado"))?;
    sanitize_with_revision(&revision, payload)
}

/// The save reader validated the transaction before requesting this projection.
pub(super) fn sanitize_with_revision(revision: &[u8], payload: &[u8]) -> Result<Vec<u8>> {
    let data: Data = serde_json::from_slice(payload)?;
    ensure!(data.versao == 1 && data.valores.len() <= 8192, "formato das preferências incompatível");
    let mut keys = BTreeSet::new();
    let mut values = Vec::new();
    for value in data.valores {
        ensure!(!value.chave.is_empty() && keys.insert(value.chave.clone()), "chave de preferências duplicada ou inválida");
        let integer = integer_progress(&value.chave);
        let string_key = string_progress(&value.chave, "");
        if !(integer || string_key) { continue; }
        ensure!(value.tipo == 0 || integer && value.tipo == 1 || string_key && value.tipo == 3,
            "tipo do progresso incompatível; backup não publicado");
        let mut safe = Value { chave: value.chave, tipo: value.tipo, inteiro: 0, numero: 0.0, texto: None };
        if value.tipo == 1 { safe.inteiro = value.inteiro; }
        if value.tipo == 3 {
            let text = value.texto.unwrap_or_default();
            ensure!(string_progress(&safe.chave, &text), "conteúdo do progresso incompatível; backup não publicado");
            safe.texto = Some(text);
        }
        // Unused fields of an allowed key are NOT copied (e.g. a token in texto
        // attached to an integer XP record). Tombstones carry no value at all.
        values.push(safe);
    }
    let payload = serde_json::to_vec(&Data { versao: 1, valores: values })?;
    let mut sha = Sha256::new();
    sha.update(revision);
    sha.update(&payload);
    let mut output = revision.to_vec();
    output.extend(sha.finalize());
    output.extend(payload);
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(super) fn transaction(json: serde_json::Value) -> Vec<u8> {
        let mut bytes = 7i64.to_le_bytes().to_vec();
        let data = serde_json::to_vec(&json).unwrap();
        let mut sha = Sha256::new();
        sha.update(&bytes);
        sha.update(&data);
        bytes.extend(sha.finalize());
        bytes.extend(data);
        bytes
    }

    #[test]
    fn preserves_progress_but_never_credentials_identity_audio_or_hidden_fields() {
        let bytes = transaction(json!({"versao":1,"valores":[
            {"chave":"CostaProgress.XP","tipo":1,"inteiro":1500,"texto":"HIDDEN_SECRET"},
            {"chave":"CostaSlot3.CostaProgress.Perks","tipo":1,"inteiro":3},
            {"chave":"CostaAch.finish_campaign","tipo":1,"inteiro":1},
            {"chave":"CostaParkourPremiosPendentes-v1","tipo":1,"inteiro":5},
            {"chave":"CostaSlot2.CostaParkourRecord-v1-0-deadbeef","tipo":3,"texto":"123;456"},
            {"chave":"CostaMapVisits-v1","tipo":3,"texto":"1:-22:5:600;2:100:4:-5"},
            {"chave":"CostaMultiplayerName","tipo":3,"texto":"PRIVATE_NAME"},
            {"chave":"CostaSessionIdentity","tipo":3,"texto":"PRIVATE_KEY"},
            {"chave":"CostaResumeKey","tipo":3,"texto":"RESUME_SECRET"},
            {"chave":"unity.services.authentication.session_token","tipo":3,"texto":"SESSION_SECRET"},
            {"chave":"CostaRelayAddress","tipo":3,"texto":"PRIVATE_ADDRESS"},
            {"chave":"CostaAudioMaster","tipo":2,"numero":0.8},
            {"chave":"CostaProgress.XP.token","tipo":3,"texto":"PREFIX_SECRET"}
        ]}));
        let safe = sanitize(&bytes).unwrap();
        assert_eq!(&safe[..8], &bytes[..8]);
        assert!(sanitize(&safe).is_ok()); // checksum remains readable by the game
        let data: Data = serde_json::from_slice(&safe[40..]).unwrap();
        assert_eq!(data.valores.len(), 6);
        assert_eq!(data.valores[0].inteiro, 1500);
        let text = String::from_utf8_lossy(&safe[40..]);
        for private in ["SECRET", "PRIVATE", "CostaResumeKey", "CostaMultiplayerName", "CostaAudio"] {
            assert!(!text.contains(private), "{private}");
        }
        let bad = transaction(json!({"versao":1,"valores":[
            {"chave":"CostaBag","tipo":3,"texto":"token:secret"}]}));
        assert!(sanitize(&bad).is_err());
    }

    #[test]
    fn corruption_unknown_schema_and_duplicate_progress_abort_instead_of_silent_loss() {
        let mut valid = transaction(json!({"versao":1,"valores":[]}));
        valid[8] ^= 1;
        assert!(sanitize(&valid).is_err());
        assert!(sanitize(&transaction(json!({"versao":2,"valores":[]}))).is_err());
        let duplicate = json!({"versao":1,"valores":[
            {"chave":"CostaProgress.XP","tipo":1,"inteiro":1},
            {"chave":"CostaProgress.XP","tipo":1,"inteiro":2}]});
        assert!(sanitize(&transaction(duplicate)).is_err());
    }
}
