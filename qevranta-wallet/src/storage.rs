//! Encrypted wallet file: Argon2id (64 MiB, t=3, p=1) -> XChaCha20-Poly1305.
//!
//! On disk (JSON):
//! `{"format":"zecnero-wallet","version":3,"network":"Testnet","coin":"zecnero","kdf":{...},"nonce":b64,"ciphertext":b64}`.
//! The header (everything but the ciphertext) is the AEAD associated data, so it cannot be
//! altered without detection. Writes are atomic: temp file in the same directory, fsync,
//! rename, fsync of the directory. A fresh salt and nonce are drawn for every write.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::error::{Result, WalletError};
use crate::params::{Network, ZcashCoin};

pub const FORMAT: &str = "zecnero-wallet";
/// Version written: 3 (multi-coin). The header carries the wallet's coin (`coin`: "zecnero"
/// or "zcash"), authenticated as part of the AEAD associated data like every other header
/// field.
///
/// Version history:
/// - v1 (zecnero-wallet 0.2.x): scan checkpoints had no Orchard tree or notes. Read and
///   migrated by `Wallet::open` (the shielded scan restarts from the birthday).
/// - v2 (zecnero-wallet 0.2.x, API v4): the Orchard-capable format; checkpoints carry the
///   Orchard tree and notes. A 0.2.x wallet refuses a v2 file
///   (`UnsupportedWalletVersion`), so it can never rewrite one without its Orchard state.
/// - v3: adds the coin field. A v1 or v2 file predates the field and is read as Zecnero.
///   Its AAD is the frozen pre-coin header serialization (see `aad`).
pub const VERSION: u32 = 3;
/// Oldest version read.
pub const MIN_VERSION: u32 = 1;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct KdfParams {
    pub alg: String,
    pub m_cost_kib: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub salt: String,
}

fn default_coin() -> ZcashCoin {
    ZcashCoin::Zecnero
}

#[derive(Serialize, Deserialize, Clone, Debug)]
struct Header {
    format: String,
    version: u32,
    network: Network,
    /// The wallet's coin. v1/v2 files have no field and are Zecnero. Part of the header,
    /// so it is authenticated by the AEAD (the header is the associated data): it cannot
    /// be edited without the ciphertext failing to open.
    #[serde(default = "default_coin")]
    coin: ZcashCoin,
    kdf: KdfParams,
    nonce: String,
}

#[derive(Serialize, Deserialize)]
struct FileRepr {
    #[serde(flatten)]
    header: Header,
    ciphertext: String,
}

/// Largest wallet file read: a wallet with a long history is far below this.
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

fn kdf_defaults() -> (u32, u32, u32) {
    // Tests may lower the cost; production files always record what was used. The lowered
    // cost applies only under `cfg(test)`, so no environment variable can weaken a wallet file.
    if cfg!(test) {
        (8 * 1024, 1, 1)
    } else {
        (64 * 1024, 3, 1)
    }
}

fn derive_key(passphrase: &str, kdf: &KdfParams) -> Result<Zeroizing<[u8; 32]>> {
    if kdf.alg != "argon2id" {
        return Err(WalletError::CorruptWalletFile(format!(
            "unknown kdf {}",
            kdf.alg
        )));
    }
    if kdf.m_cost_kib < 8 * 1024 || kdf.t_cost < 1 || kdf.p_cost < 1 {
        return Err(WalletError::CorruptWalletFile(
            "kdf parameters too weak".into(),
        ));
    }
    let salt = B64
        .decode(&kdf.salt)
        .map_err(|_| WalletError::CorruptWalletFile("bad salt".into()))?;
    if salt.len() < 16 {
        return Err(WalletError::CorruptWalletFile("salt is too short".into()));
    }
    let params = Params::new(kdf.m_cost_kib, kdf.t_cost, kdf.p_cost, Some(32))
        .map_err(|e| WalletError::CorruptWalletFile(e.to_string()))?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), &salt, &mut key[..])
        .map_err(|e| WalletError::Internal(e.to_string()))?;
    Ok(key)
}

/// The header as written before the coin field existed (file versions 1 and 2): the same
/// fields in the same order, with no `coin`. Kept frozen so the AEAD associated data of
/// old files still reproduces byte for byte: the current `Header` serializes `coin`
/// between `network` and `kdf`, so re-serializing it would change the AAD and every
/// pre-coin file would fail authentication.
#[derive(Serialize)]
struct HeaderV1<'a> {
    format: &'a str,
    version: u32,
    network: Network,
    kdf: &'a KdfParams,
    nonce: &'a str,
}

/// The associated data for a header. Files up to version 2 were authenticated without a
/// `coin` field, so their AAD is the frozen pre-coin serialization; version 3 and later
/// authenticate the full header (including `coin`).
fn aad(h: &Header) -> Vec<u8> {
    if h.version <= 2 {
        serde_json::to_vec(&HeaderV1 {
            format: &h.format,
            version: h.version,
            network: h.network,
            kdf: &h.kdf,
            nonce: &h.nonce,
        })
        .expect("header serializes")
    } else {
        serde_json::to_vec(h).expect("header serializes")
    }
}

/// Encrypts `plaintext` and atomically writes it to `path` (Zecnero, the default coin).
pub fn write_encrypted(
    path: &Path,
    network: Network,
    passphrase: &str,
    plaintext: &[u8],
) -> Result<()> {
    write_encrypted_for(path, ZcashCoin::Zecnero, network, passphrase, plaintext)
}

/// As [`write_encrypted`], for any coin of the Zcash family: the coin goes into the
/// authenticated header.
pub fn write_encrypted_for(
    path: &Path,
    coin: ZcashCoin,
    network: Network,
    passphrase: &str,
    plaintext: &[u8],
) -> Result<()> {
    write_encrypted_as_for(path, coin, network, passphrase, plaintext, VERSION)
}

/// As [`write_encrypted`], with `version` in the header: tests write older releases' files
/// with it. Always Zecnero; a fixture for another coin uses [write_encrypted_as_for].
pub(crate) fn write_encrypted_as(
    path: &Path,
    network: Network,
    passphrase: &str,
    plaintext: &[u8],
    version: u32,
) -> Result<()> {
    write_encrypted_as_for(path, ZcashCoin::Zecnero, network, passphrase, plaintext, version)
}

pub(crate) fn write_encrypted_as_for(
    path: &Path,
    coin: ZcashCoin,
    network: Network,
    passphrase: &str,
    plaintext: &[u8],
    version: u32,
) -> Result<()> {
    let (m, t, p) = kdf_defaults();
    write_encrypted_with(path, coin, network, passphrase, plaintext, version, (m, t, p))
}

/// As [`write_encrypted`] with explicit Argon2id settings. Test-only: it lets a test write a
/// file below the current defaults, which the production path never does.
#[cfg(test)]
pub(crate) fn write_encrypted_with_kdf_for_test(
    path: &Path,
    network: Network,
    passphrase: &str,
    plaintext: &[u8],
    m: u32,
    t: u32,
    p: u32,
) -> Result<()> {
    write_encrypted_with(
        path,
        ZcashCoin::Zecnero,
        network,
        passphrase,
        plaintext,
        VERSION,
        (m, t, p),
    )
}

fn write_encrypted_with(
    path: &Path,
    coin: ZcashCoin,
    network: Network,
    passphrase: &str,
    plaintext: &[u8],
    version: u32,
    (m, t, p): (u32, u32, u32),
) -> Result<()> {
    let mut rng = rand::rngs::OsRng;
    let mut salt = [0u8; 16];
    rng.fill_bytes(&mut salt);
    let mut nonce = [0u8; 24];
    rng.fill_bytes(&mut nonce);
    let header = Header {
        format: FORMAT.into(),
        version,
        network,
        coin,
        kdf: KdfParams {
            alg: "argon2id".into(),
            m_cost_kib: m,
            t_cost: t,
            p_cost: p,
            salt: B64.encode(salt),
        },
        nonce: B64.encode(nonce),
    };
    let key = derive_key(passphrase, &header.kdf)?;
    let cipher = XChaCha20Poly1305::new_from_slice(&key[..]).expect("32-byte key");
    let ct = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad: &aad(&header),
            },
        )
        .map_err(|_| WalletError::Internal("encryption failed".into()))?;
    let repr = FileRepr {
        header,
        ciphertext: B64.encode(ct),
    };
    let bytes =
        serde_json::to_vec_pretty(&repr).map_err(|e| WalletError::Internal(e.to_string()))?;
    atomic_write(path, &bytes)
}

/// Reads and decrypts. Returns the network recorded in the header and the plaintext.
pub fn read_encrypted(path: &Path, passphrase: &str) -> Result<(Network, Zeroizing<Vec<u8>>)> {
    read_encrypted_versioned(path, passphrase).map(|(n, _, p)| (n, p))
}

/// As `read_encrypted`, also returning the file's format version.
pub fn read_encrypted_versioned(
    path: &Path,
    passphrase: &str,
) -> Result<(Network, u32, Zeroizing<Vec<u8>>)> {
    read_encrypted_full(path, passphrase).map(|(_, n, v, p)| (n, v, p))
}

/// Reads and decrypts, returning everything the authenticated header records: the coin,
/// the network, the format version and the plaintext.
pub fn read_encrypted_full(
    path: &Path,
    passphrase: &str,
) -> Result<(ZcashCoin, Network, u32, Zeroizing<Vec<u8>>)> {
    // Size is checked before reading, so a huge or hostile file is never loaded into memory.
    let len = match fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(WalletError::FileNotFound(path.to_path_buf()))
        }
        Err(e) => return Err(e.into()),
    };
    if len > MAX_FILE_BYTES {
        return Err(WalletError::CorruptWalletFile(format!(
            "file is {len} bytes, over the {MAX_FILE_BYTES}-byte limit"
        )));
    }
    let bytes = match fs::read(path) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(WalletError::FileNotFound(path.to_path_buf()))
        }
        Err(e) => return Err(e.into()),
    };
    let repr: FileRepr = serde_json::from_slice(&bytes)
        .map_err(|e| WalletError::CorruptWalletFile(e.to_string()))?;
    if repr.header.format != FORMAT {
        return Err(WalletError::CorruptWalletFile(
            "not a zecnero-wallet file".into(),
        ));
    }
    if !(MIN_VERSION..=VERSION).contains(&repr.header.version) {
        return Err(WalletError::UnsupportedWalletVersion(repr.header.version));
    }
    let nonce = B64
        .decode(&repr.header.nonce)
        .ok()
        .filter(|n| n.len() == 24)
        .ok_or_else(|| WalletError::CorruptWalletFile("bad nonce".into()))?;
    let ct = B64
        .decode(&repr.ciphertext)
        .map_err(|_| WalletError::CorruptWalletFile("bad ciphertext".into()))?;
    let key = derive_key(passphrase, &repr.header.kdf)?;
    let cipher = XChaCha20Poly1305::new_from_slice(&key[..]).expect("32-byte key");
    let pt = cipher
        .decrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: &ct,
                aad: &aad(&repr.header),
            },
        )
        .map_err(|_| WalletError::WrongPassphrase)?;
    Ok((repr.header.coin, repr.header.network, repr.header.version, Zeroizing::new(pt)))
}

/// The Argon2id settings recorded in the header of the wallet file at `path`. Only the
/// header is parsed: nothing is decrypted.
pub fn file_kdf(path: &Path) -> Result<KdfParams> {
    let bytes = fs::read(path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => WalletError::FileNotFound(path.to_path_buf()),
        _ => e.into(),
    })?;
    let repr: FileRepr = serde_json::from_slice(&bytes)
        .map_err(|e| WalletError::CorruptWalletFile(e.to_string()))?;
    Ok(repr.header.kdf)
}

/// True when a file's recorded KDF settings are below what new files are written with.
/// Such a file is re-sealed on unlock so it moves to the current settings.
pub fn kdf_below_current(kdf: &KdfParams) -> bool {
    let (m, t, p) = kdf_defaults();
    kdf.m_cost_kib < m || kdf.t_cost < t || kdf.p_cost < p
}

/// Whether `passphrase` derives the key of the wallet file at `path`: the check runs the
/// file's own Argon2id parameters and the AEAD open, so a wrong guess costs the full KDF,
/// and the decrypted payload is dropped (zeroized) at once.
pub fn verify_passphrase(path: &Path, passphrase: &str) -> Result<bool> {
    match read_encrypted_full(path, passphrase) {
        Ok(_) => Ok(true),
        Err(WalletError::WrongPassphrase) => Ok(false),
        Err(e) => Err(e),
    }
}

/// Takes an exclusive, non-blocking lock on `<wallet>.lock` next to the wallet file. The lock
/// is released when the returned file is dropped (or the process dies). Only one Wallet (GUI,
/// CLI, any process) can have a given wallet file open at a time.
pub fn lock_wallet(path: &Path) -> Result<fs::File> {
    use fs2::FileExt;
    let lock = lock_path(path)?;
    let mut opts = fs::OpenOptions::new();
    opts.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        // A planted symlink at the lock name is refused, so the lock cannot be redirected to
        // (or make the wallet open) a file somewhere else.
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let f = opts.open(&lock)?;
    f.try_lock_exclusive()
        .map_err(|_| WalletError::WalletInUse(path.to_path_buf()))?;
    Ok(f)
}

/// `<wallet>.lock` in the wallet's real directory. The directory is resolved through any
/// symlinks first, so two paths that name the same directory always lock the same file.
fn lock_path(path: &Path) -> Result<PathBuf> {
    let dir = match path.parent() {
        Some(d) if !d.as_os_str().is_empty() => {
            fs::create_dir_all(d)?;
            fs::canonicalize(d)?
        }
        _ => PathBuf::from("."),
    };
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(".lock");
    Ok(dir.join(name))
}

fn tmp_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    // The PID alone can repeat across processes (containers, sandboxes), so a random suffix
    // is added. The temp file is created exclusively, so a collision fails instead of
    // overwriting another writer's file.
    let mut salt = [0u8; 8];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let hex: String = salt.iter().map(|b| format!("{b:02x}")).collect();
    name.push(format!(".tmp{}-{hex}", std::process::id()));
    path.with_file_name(name)
}

#[cfg(test)]
thread_local! {
    /// Tests set this to make the next `atomic_write` on this thread fail before touching disk.
    pub(crate) static FAIL_NEXT_WRITE: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    #[cfg(test)]
    if FAIL_NEXT_WRITE.with(|f| f.replace(false)) {
        return Err(WalletError::Internal("injected write failure".into()));
    }
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            fs::create_dir_all(dir)?;
        }
    }
    let tmp = tmp_path(path);
    {
        let mut opts = fs::OpenOptions::new();
        // create_new: fails if the name exists (a symlink included), never follows it.
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut f = opts.open(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(e.into());
    }
    #[cfg(unix)]
    if let Some(dir) = path.parent() {
        let dir = if dir.as_os_str().is_empty() {
            Path::new(".")
        } else {
            dir
        };
        if let Ok(d) = fs::File::open(dir) {
            let _ = d.sync_all();
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_is_exclusive_and_released_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("w.wallet");
        let l1 = lock_wallet(&p).unwrap();
        assert!(matches!(lock_wallet(&p), Err(WalletError::WalletInUse(_))));
        drop(l1);
        let _l2 = lock_wallet(&p).unwrap();
    }

    #[test]
    fn roundtrip_and_wrong_passphrase_and_tamper() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("w.wallet");
        write_encrypted(&p, Network::Regtest, "pw", b"secret data").unwrap();
        let (n, pt) = read_encrypted(&p, "pw").unwrap();
        assert_eq!(n, Network::Regtest);
        assert_eq!(&pt[..], b"secret data");
        assert!(matches!(
            read_encrypted(&p, "nope"),
            Err(WalletError::WrongPassphrase)
        ));
        let raw = fs::read_to_string(&p).unwrap();
        assert!(!raw.contains("secret"));
        // Changing the header network must fail authentication.
        fs::write(&p, raw.replace("\"Regtest\"", "\"Testnet\"")).unwrap();
        assert!(matches!(
            read_encrypted(&p, "pw"),
            Err(WalletError::WrongPassphrase)
        ));
    }

    /// A file this version cannot read is refused before any key is derived from it: another
    /// format, a version outside `MIN_VERSION..=VERSION`, an unknown or weakened KDF, a bad
    /// nonce or ciphertext. Header fields that pass those checks are authenticated.
    #[test]
    fn unreadable_files_are_refused() {
        use serde_json::Value;
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("w.wallet");
        assert!(matches!(
            read_encrypted(&p, "pw"),
            Err(WalletError::FileNotFound(_))
        ));
        for v in [0, VERSION + 1] {
            write_encrypted_as(&p, Network::Regtest, "pw", b"x", v).unwrap();
            assert!(
                matches!(read_encrypted(&p, "pw"), Err(WalletError::UnsupportedWalletVersion(n)) if n == v),
                "version {v}"
            );
        }
        write_encrypted_as(&p, Network::Regtest, "pw", b"x", MIN_VERSION).unwrap();
        let (_, v, pt) = read_encrypted_versioned(&p, "pw").unwrap();
        assert_eq!((v, &pt[..]), (MIN_VERSION, &b"x"[..]));

        write_encrypted(&p, Network::Regtest, "pw", b"x").unwrap();
        let good: Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
        type Edit = fn(&mut Value);
        let read_with = |f: Edit| {
            let mut v = good.clone();
            f(&mut v);
            fs::write(&p, serde_json::to_vec(&v).unwrap()).unwrap();
            read_encrypted(&p, "pw")
        };
        let corrupt: [(&str, Edit); 7] = [
            ("format", |v| v["format"] = "zcash-wallet".into()),
            ("kdf", |v| v["kdf"]["alg"] = "scrypt".into()),
            ("memory cost", |v| v["kdf"]["m_cost_kib"] = 1024.into()),
            ("time cost", |v| v["kdf"]["t_cost"] = 0.into()),
            ("salt", |v| v["kdf"]["salt"] = "not base64!".into()),
            ("nonce", |v| v["nonce"] = B64.encode([0u8; 12]).into()),
            ("ciphertext", |v| v["ciphertext"] = "not base64!".into()),
        ];
        for (what, f) in corrupt {
            assert!(
                matches!(read_with(f), Err(WalletError::CorruptWalletFile(_))),
                "{what}"
            );
        }
        let tampered: [(&str, Edit); 3] = [
            ("memory cost", |v| {
                v["kdf"]["m_cost_kib"] = (16 * 1024).into()
            }),
            ("salt", |v| v["kdf"]["salt"] = B64.encode([7u8; 16]).into()),
            ("nonce", |v| v["nonce"] = B64.encode([7u8; 24]).into()),
        ];
        for (what, f) in tampered {
            assert!(
                matches!(read_with(f), Err(WalletError::WrongPassphrase)),
                "{what}"
            );
        }
        fs::write(&p, b"not json").unwrap();
        assert!(matches!(
            read_encrypted(&p, "pw"),
            Err(WalletError::CorruptWalletFile(_))
        ));
    }

    /// A write replaces the whole file, leaves no temporary file next to it and, on Unix,
    /// gives the file to its owner only.
    #[test]
    fn atomic_write_replaces_the_file_and_leaves_nothing_else() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("new-dir").join("w.wallet");
        atomic_write(&p, b"the first, longer contents").unwrap();
        atomic_write(&p, b"second").unwrap();
        assert_eq!(fs::read(&p).unwrap(), b"second");
        let names: Vec<_> = fs::read_dir(p.parent().unwrap())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(names, ["w.wallet"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    /// A symlink planted at the lock name must not be followed: the lock is refused, and the
    /// file it points to is not opened or changed.
    #[cfg(unix)]
    #[test]
    fn lock_refuses_a_symlink_at_the_lock_name() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("w.wallet");
        let target = dir.path().join("elsewhere");
        fs::write(&target, b"keep").unwrap();
        std::os::unix::fs::symlink(&target, dir.path().join("w.wallet.lock")).unwrap();
        assert!(lock_wallet(&p).is_err());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
    }

    /// A file written before the coin field existed (versions 1 and 2) must still open: its
    /// AEAD associated data is the frozen pre-coin header serialization (no `coin`), not the
    /// current `Header` (which would serialize `coin` in and change the AAD). Build such a
    /// file by hand exactly as the 0.2.x writer did: header JSON without `coin`, encrypted
    /// over that header, and check `read_encrypted_full` returns the coin as Zecnero.
    #[test]
    fn legacy_v1_v2_files_authenticate_with_the_frozen_aad() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("w.wallet");
        let (m, tcost, pcost) = kdf_defaults();
        let salt = B64.encode([3u8; 16]);
        let nonce_bytes = [5u8; 24];
        let nonce = B64.encode(nonce_bytes);
        let kdf = KdfParams {
            alg: "argon2id".into(),
            m_cost_kib: m,
            t_cost: tcost,
            p_cost: pcost,
            salt: salt.clone(),
        };
        // The pre-coin header exactly as 0.2.x serialized it (no `coin` field).
        #[derive(Serialize)]
        struct LegacyHeader<'a> {
            format: &'a str,
            version: u32,
            network: Network,
            kdf: &'a KdfParams,
            nonce: &'a str,
        }
        let legacy = LegacyHeader {
            format: FORMAT,
            version: 2,
            network: Network::Testnet,
            kdf: &kdf,
            nonce: &nonce,
        };
        let aad_bytes = serde_json::to_vec(&legacy).unwrap();
        let key = derive_key("pw", &kdf).unwrap();
        let cipher = XChaCha20Poly1305::new_from_slice(&key[..]).unwrap();
        let ct = cipher
            .encrypt(
                XNonce::from_slice(&nonce_bytes),
                Payload {
                    msg: b"legacy payload",
                    aad: &aad_bytes,
                },
            )
            .unwrap();
        // File on disk: the legacy header fields plus the ciphertext (no `coin` key at all).
        let file = serde_json::json!({
            "format": FORMAT,
            "version": 2,
            "network": "Testnet",
            "kdf": { "alg": "argon2id", "m_cost_kib": m, "t_cost": tcost, "p_cost": pcost, "salt": salt },
            "nonce": nonce,
            "ciphertext": B64.encode(&ct),
        });
        fs::write(&p, serde_json::to_vec(&file).unwrap()).unwrap();

        let (coin, net, version, pt) = read_encrypted_full(&p, "pw").unwrap();
        assert_eq!(coin, ZcashCoin::Zecnero);
        assert_eq!((net, version), (Network::Testnet, 2));
        assert_eq!(&pt[..], b"legacy payload");

        // Tampering with the legacy header still fails authentication.
        let mut v: serde_json::Value = serde_json::from_slice(&fs::read(&p).unwrap()).unwrap();
        v["network"] = "Regtest".into();
        fs::write(&p, serde_json::to_vec(&v).unwrap()).unwrap();
        assert!(matches!(
            read_encrypted_full(&p, "pw"),
            Err(WalletError::WrongPassphrase)
        ));
    }
}
