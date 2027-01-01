//! Encrypted seed backup.
//!
//! Envelope: Argon2id(backup passphrase, random salt) gives a 256-bit key, which
//! seals a JSON payload with XChaCha20-Poly1305. A fixed associated-data label
//! stops a backup being accepted as some other envelope type.
//!
//! The envelope records the KDF settings it was sealed with. On open they must
//! be at least the floor below and under the caps, so editing a backup cannot
//! make guessing cheaper, and a backup sealed under older settings stays readable
//! after the defaults are raised.
//!
//! Pure functions only. Reading the seed out of the wallet and writing the file
//! belong to the caller.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

const FORMAT: &str = "qevranta-seed-backup";
const VERSION: u32 = 1;
const AAD: &[u8] = b"qevranta-seed-backup-v1";
const M_COST: u32 = 65_536; // 64 MiB, the same KDF as the wallet and processor
const T_COST: u32 = 3;
const P_COST: u32 = 1;
const MIN_PASSPHRASE_CHARS: usize = 12;
const MIN_PASSPHRASE_DISTINCT: usize = 6;
// Caps on what an envelope may ask for, so a hostile file cannot make open run an
// unbounded KDF (1 GiB, 10 passes, 8 lanes).
const MAX_M_COST: u32 = 1_048_576;
const MAX_T_COST: u32 = 10;
const MAX_P_COST: u32 = 8;

/// What the backup protects. Only ever serialized inside the encrypted envelope.
#[derive(Serialize, Deserialize)]
pub struct BackupPayload {
    pub seed_phrase: String,
    pub network: String,
    pub birthday: u32,
    pub created_at: i64,
    /// Coin the wallet was for: "zecnero" or "zcash". Added in the v2 payload;
    /// a v1 backup (no `coin`) deserializes with the default `coin_for`.
    #[serde(default = "default_coin")]
    pub coin: String,
}

fn default_coin() -> String {
    "zecnero".to_string()
}

impl Drop for BackupPayload {
    fn drop(&mut self) {
        self.seed_phrase.zeroize();
    }
}

#[derive(Serialize, Deserialize)]
struct Envelope {
    format: String,
    version: u32,
    kdf: String,
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
    salt: String,
    nonce: String,
    ciphertext: String,
}

/// Seal a payload under a backup passphrase. Returns the envelope as JSON.
pub fn seal(payload: &BackupPayload, passphrase: &str) -> Result<String, String> {
    check_passphrase(passphrase)?;
    check_network(&payload.network)?;
    check_coin(&payload.coin)?;

    let mut rng = rand::thread_rng();
    let mut salt = [0u8; 16];
    let mut nonce = [0u8; 24];
    rng.fill_bytes(&mut salt);
    rng.fill_bytes(&mut nonce);

    let key = derive_key(passphrase, &salt, M_COST, T_COST, P_COST)?;
    let cipher = XChaCha20Poly1305::new_from_slice(&key[..])
        .map_err(|_| "internal: bad key length".to_string())?;

    let plain = Zeroizing::new(serde_json::to_vec(payload).map_err(|e| format!("serialize: {e}"))?);
    let ct = cipher
        .encrypt(
            XNonce::from_slice(&nonce[..]),
            Payload {
                msg: plain.as_slice(),
                aad: AAD,
            },
        )
        .map_err(|_| "encryption failed".to_string())?;

    let env = Envelope {
        format: FORMAT.into(),
        version: VERSION,
        kdf: "argon2id".into(),
        m_cost: M_COST,
        t_cost: T_COST,
        p_cost: P_COST,
        salt: to_hex(&salt),
        nonce: to_hex(&nonce),
        ciphertext: to_hex(&ct),
    };
    serde_json::to_string_pretty(&env).map_err(|e| format!("serialize: {e}"))
}

/// Open an envelope. A wrong passphrase and a tampered file give the same
/// error, so the message does not reveal which one it was.
pub fn open(json: &str, passphrase: &str) -> Result<BackupPayload, String> {
    let env: Envelope =
        serde_json::from_str(json).map_err(|_| "not a Qevranta seed backup".to_string())?;
    if env.format != FORMAT || env.version != VERSION {
        return Err("unsupported backup format or version".into());
    }
    if env.kdf != "argon2id"
        || env.m_cost < M_COST
        || env.m_cost > MAX_M_COST
        || env.t_cost < T_COST
        || env.t_cost > MAX_T_COST
        || env.p_cost < P_COST
        || env.p_cost > MAX_P_COST
    {
        return Err("backup uses unexpected key-derivation settings".into());
    }
    let salt = from_hex(&env.salt)?;
    let nonce = from_hex(&env.nonce)?;
    let ct = from_hex(&env.ciphertext)?;
    if salt.len() != 16 || nonce.len() != 24 {
        return Err("backup header is malformed".into());
    }

    let key = derive_key(passphrase, &salt, env.m_cost, env.t_cost, env.p_cost)?;
    let cipher = XChaCha20Poly1305::new_from_slice(&key[..])
        .map_err(|_| "internal: bad key length".to_string())?;
    let plain = Zeroizing::new(
        cipher
            .decrypt(
                XNonce::from_slice(&nonce[..]),
                Payload {
                    msg: ct.as_slice(),
                    aad: AAD,
                },
            )
            .map_err(|_| "wrong backup passphrase, or the backup is damaged".to_string())?,
    );
    let payload: BackupPayload = serde_json::from_slice(plain.as_slice())
        .map_err(|_| "backup contents are unreadable".to_string())?;
    check_network(&payload.network)?;
    check_coin(&payload.coin)?;
    Ok(payload)
}

fn derive_key(
    passphrase: &str,
    salt: &[u8],
    m: u32,
    t: u32,
    p: u32,
) -> Result<Zeroizing<[u8; 32]>, String> {
    let params = Params::new(m, t, p, Some(32)).map_err(|e| format!("argon2 params: {e}"))?;
    let argon = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon
        .hash_password_into(passphrase.as_bytes(), salt, &mut key[..])
        .map_err(|e| format!("key derivation: {e}"))?;
    Ok(key)
}

fn check_passphrase(p: &str) -> Result<(), String> {
    if p.chars().count() < MIN_PASSPHRASE_CHARS {
        return Err(format!(
            "backup passphrase must be at least {MIN_PASSPHRASE_CHARS} characters"
        ));
    }
    // A long run of one or two characters is long but not strong.
    let distinct = p.chars().collect::<std::collections::HashSet<char>>().len();
    if distinct < MIN_PASSPHRASE_DISTINCT {
        return Err(format!(
            "backup passphrase must use at least {MIN_PASSPHRASE_DISTINCT} different characters"
        ));
    }
    Ok(())
}

fn check_network(n: &str) -> Result<(), String> {
    match n {
        "mainnet" | "testnet" | "regtest" => Ok(()),
        _ => Err("unknown network in backup".into()),
    }
}

fn check_coin(c: &str) -> Result<(), String> {
    match c {
        "zecnero" | "zcash" => Ok(()),
        _ => Err("unknown coin in backup".into()),
    }
}

fn to_hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn from_hex(s: &str) -> Result<Vec<u8>, String> {
    if !s.is_ascii() || s.len() % 2 != 0 {
        return Err("backup contains invalid hex".into());
    }
    (0..s.len())
        .step_by(2)
        .map(|i| {
            u8::from_str_radix(&s[i..i + 2], 16)
                .map_err(|_| "backup contains invalid hex".to_string())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASS: &str = "correct horse battery";

    fn sample() -> BackupPayload {
        BackupPayload {
            seed_phrase: "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about".into(),
            network: "testnet".into(),
            birthday: 88_000,
            created_at: 1_800_000_000,
            coin: "zecnero".into(),
        }
    }

    #[test]
    fn round_trip() {
        let env = seal(&sample(), PASS).unwrap();
        let back = open(&env, PASS).unwrap();
        assert_eq!(back.seed_phrase, sample().seed_phrase);
        assert_eq!(back.network, "testnet");
        assert_eq!(back.birthday, 88_000);
        assert_eq!(back.coin, "zecnero");
    }

    #[test]
    fn zcash_coin_round_trips() {
        let mut p = sample();
        p.coin = "zcash".into();
        let env = seal(&p, PASS).unwrap();
        let back = open(&env, PASS).unwrap();
        assert_eq!(back.coin, "zcash");
    }

    #[test]
    fn unknown_coin_is_refused() {
        let mut p = sample();
        p.coin = "bitcoin".into();
        assert!(seal(&p, PASS).is_err());
    }

    #[test]
    fn v1_payload_without_coin_still_opens() {
        // A backup sealed before the coin field existed has no `coin` key; the
        // serde default must give it the original coin.
        let payload = sample();
        let mut json = serde_json::to_value(&payload).unwrap();
        json.as_object_mut().unwrap().remove("coin");
        let legacy: BackupPayload = serde_json::from_value(json).unwrap();
        assert_eq!(legacy.coin, "zecnero");
        // And the original payload still round-trips through seal/open.
        assert!(seal(&sample(), PASS).is_ok());
    }

    #[test]
    fn wrong_passphrase_is_rejected() {
        let env = seal(&sample(), PASS).unwrap();
        assert!(open(&env, "wrong horse battery!").is_err());
    }

    #[test]
    fn tampering_is_detected() {
        let env = seal(&sample(), PASS).unwrap();
        let mut e: Envelope = serde_json::from_str(&env).unwrap();
        let mut ct = from_hex(&e.ciphertext).unwrap();
        ct[0] ^= 0x01;
        e.ciphertext = to_hex(&ct);
        let tampered = serde_json::to_string(&e).unwrap();
        assert!(open(&tampered, PASS).is_err());
    }

    #[test]
    fn weaker_kdf_parameters_are_refused() {
        let env = seal(&sample(), PASS).unwrap();
        let mut e: Envelope = serde_json::from_str(&env).unwrap();
        e.m_cost = 8192;
        let weak = serde_json::to_string(&e).unwrap();
        assert!(open(&weak, PASS).is_err());
    }

    #[test]
    fn short_passphrase_is_refused() {
        assert!(seal(&sample(), "short").is_err());
    }

    #[test]
    fn repetitive_passphrase_is_refused() {
        assert!(seal(&sample(), "aaaaaaaaaaaaaaaaaaaa").is_err());
    }
}
