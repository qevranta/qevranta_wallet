//! tor-embedded: in-process Tor (arti-client) behind a stable C ABI.
//! v7: SOCKS5 listener bound after ready_for_traffic, real port exposed over
//! the ABI, watch-based shutdown for both the runtime and the listener.
//!
//! Own workspace, own Cargo.lock. arti-client 0.48 + tor-rtcompat 0.48,
//! tokio + rustls, SQLite compiled in (feature "static").
//!
//! ABI (locked):
//!   tor_embedded_init()        -> u8   0 started, 1 busy, 2 failed
//!   tor_embedded_phase()       -> *const c_char stopped | starting |
//!                                      downloading directory | building
//!                                      circuits | connected | failed
//!   tor_embedded_last_error()  -> *const c_char
//!   tor_embedded_stop()
//!   tor_embedded_set_datadir(path)
//!   tor_embedded_socks_port()  -> u16  0 until the listener is bound
//!
//! Lifecycle contract: init is refused while a session is active (1..=4) or
//! while a previous boot thread is still unwinding. stop() signals shutdown;
//! the boot thread exits on its own and clears THREAD_ALIVE. Failed sessions
//! tear themselves down so init can retry.

mod socks;

use std::ffi::{c_char, CStr, CString};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use arti_client::config::TorClientConfigBuilder;
use arti_client::{TorClient, TorClientConfig};
use tokio::net::TcpListener;
use tokio::sync::{oneshot, watch};
use tor_rtcompat::tokio::TokioRustlsRuntime;

type Client = Arc<TorClient<TokioRustlsRuntime>>;

static PHASE: AtomicU8 = AtomicU8::new(0);
static RUNTIME: Mutex<Option<Arc<tokio::runtime::Runtime>>> = Mutex::new(None);
static DATA_DIR: OnceLock<String> = OnceLock::new();
static LAST_ERROR: Mutex<Option<CString>> = Mutex::new(None);
static CLIENT: Mutex<Option<Client>> = Mutex::new(None);
static SHUTDOWN: Mutex<Option<oneshot::Sender<()>>> = Mutex::new(None);
static SOCKS_SHUTDOWN: Mutex<Option<watch::Sender<bool>>> = Mutex::new(None);
static SOCKS_PORT: AtomicU16 = AtomicU16::new(0);
static THREAD_ALIVE: AtomicBool = AtomicBool::new(false);

const BOOTSTRAP_TIMEOUT_SECS: u64 = 180;

/// Clears THREAD_ALIVE even if the boot thread unwinds.
struct ThreadGuard;
impl Drop for ThreadGuard {
    fn drop(&mut self) {
        THREAD_ALIVE.store(false, Ordering::SeqCst);
    }
}

fn set_phase(p: u8) {
    PHASE.store(p, Ordering::SeqCst);
}

fn phase_now() -> u8 {
    PHASE.load(Ordering::SeqCst)
}

fn fail(msg: String) {
    if let Ok(mut g) = LAST_ERROR.lock() {
        *g = CString::new(msg.as_str()).ok();
    }
    eprintln!("tor-embedded FAIL: {msg}");
    set_phase(5);
}

fn clear_error() {
    if let Ok(mut g) = LAST_ERROR.lock() {
        *g = None;
    }
}

fn signal_socks() {
    if let Ok(g) = SOCKS_SHUTDOWN.lock() {
        if let Some(tx) = g.as_ref() {
            let _ = tx.send(true);
        }
    }
}

/// State/cache dirs. Call tor_embedded_set_datadir() before the first init;
/// the OnceLock cannot be repointed afterwards.
fn tor_dirs() -> Result<(PathBuf, PathBuf), String> {
    if let Some(d) = DATA_DIR.get() {
        let base = PathBuf::from(d);
        return Ok((base.join("state"), base.join("cache")));
    }
    if cfg!(target_os = "android") {
        // Android must be told where its private storage is. A temp_dir fallback
        // would put guard state in /data/local/tmp, which other apps and the
        // shell can read.
        return Err("data directory not set: call tor_embedded_set_datadir before init".into());
    }
    let base = dirs::cache_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("qevranta-tor-embedded");
    Ok((base.join("state"), base.join("cache")))
}

fn build_config() -> Result<TorClientConfig, String> {
    let (state_dir, cache_dir) = tor_dirs()?;
    std::fs::create_dir_all(&state_dir)
        .map_err(|e| format!("state dir {}: {e}", state_dir.display()))?;
    std::fs::create_dir_all(&cache_dir)
        .map_err(|e| format!("cache dir {}: {e}", cache_dir.display()))?;
    eprintln!(
        "tor-embedded: state={} cache={}",
        state_dir.display(),
        cache_dir.display()
    );
    let mut b = TorClientConfigBuilder::from_directories(&state_dir, &cache_dir);
    // .onion dialing needs both the onion-service-client feature and this
    // filter. Clearnet destinations are unaffected.
    b.address_filter().allow_onion_addrs(true);
    b.build().map_err(|e| e.to_string())
}

fn stop_inner() {
    set_phase(0);
    SOCKS_PORT.store(0, Ordering::SeqCst);
    signal_socks();
    if let Ok(mut g) = SHUTDOWN.lock() {
        if let Some(tx) = g.take() {
            let _ = tx.send(());
        }
    }
    if let Ok(mut g) = CLIENT.lock() {
        let _ = g.take();
    }
    // Wait for the boot thread to unwind; it owns the runtime.
    for _ in 0..20 {
        if !THREAD_ALIVE.load(Ordering::SeqCst) {
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

#[no_mangle]
pub extern "C" fn tor_embedded_init() -> u8 {
    let p = phase_now();
    if (1..=4).contains(&p) {
        return 1;
    }
    if THREAD_ALIVE.load(Ordering::SeqCst) {
        return 1;
    }
    stop_inner();
    clear_error();
    set_phase(1);
    eprintln!("tor-embedded: init -> phase 1");

    let (tx, rx) = oneshot::channel::<()>();
    if let Ok(mut g) = SHUTDOWN.lock() {
        *g = Some(tx);
    } else {
        fail("shutdown slot poisoned".into());
        return 2;
    }

    THREAD_ALIVE.store(true, Ordering::SeqCst);
    let spawned = std::thread::Builder::new()
        .name("tor-boot".into())
        .spawn(move || {
            let _guard = ThreadGuard;
            eprintln!("tor-embedded: boot thread started");
            let rt = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .thread_name("tor-rt")
                .build()
            {
                Ok(rt) => Arc::new(rt),
                Err(e) => {
                    fail(format!("tokio runtime build failed: {e}"));
                    return;
                }
            };
            match RUNTIME.lock() {
                Ok(mut g) => *g = Some(rt.clone()),
                Err(_) => {
                    fail("runtime slot poisoned".into());
                    return;
                }
            }
            if let Err(e) = rt.block_on(run(rx)) {
                fail(e);
            }
            if let Ok(mut g) = RUNTIME.lock() {
                let _ = g.take();
            }
            signal_socks();
            if let Ok(rt) = Arc::try_unwrap(rt) {
                let _ = rt.shutdown_timeout(Duration::from_secs(2));
            }
            if let Ok(mut g) = CLIENT.lock() {
                let _ = g.take();
            }
            SOCKS_PORT.store(0, Ordering::SeqCst);
            eprintln!("tor-embedded: boot thread exited");
        });

    match spawned {
        Ok(_) => 0,
        Err(e) => {
            THREAD_ALIVE.store(false, Ordering::SeqCst);
            fail(format!("boot thread spawn failed: {e}"));
            2
        }
    }
}

async fn run(shutdown: oneshot::Receiver<()>) -> Result<(), String> {
    let runtime = TokioRustlsRuntime::current()
        .map_err(|e| format!("no tor runtime context: {e}"))?;
    let _ = rustls::crypto::ring::default_provider().install_default();
    eprintln!("tor-embedded: current() ok");

    let t0 = Instant::now();
    let cfg = build_config()?;
    let client = TorClient::with_runtime(runtime)
        .config(cfg)
        // Must be <= arti's 5s cap; the constant is the legal maximum.
        .local_resource_timeout(arti_client::MAX_LOCAL_RESOURCE_TIMEOUT)
        .create_unbootstrapped()
        .map_err(|e| format!("client create failed: {e:?}"))?;
    eprintln!("tor-embedded: client created (unbootstrapped)");
    if let Ok(mut g) = CLIENT.lock() {
        *g = Some(client.clone());
    } else {
        return Err("client slot poisoned".into());
    }

    // Bootstrap, with the JoinHandle awaited so a panic becomes FAIL.
    let boot_client = client.clone();
    let boot = tokio::spawn(async move {
        eprintln!("tor-embedded: bootstrap task started");
        boot_client
            .bootstrap()
            .await
            .map_err(|e| format!("bootstrap error after {:?}: {e}", t0.elapsed()))
    });
    let supervisor = tokio::spawn(async move {
        match boot.await {
            Ok(Ok(())) => eprintln!(
                "tor-embedded: bootstrap returned Ok after {:?}",
                t0.elapsed()
            ),
            Ok(Err(msg)) => fail(msg),
            Err(e) => fail(format!("bootstrap task join/panic: {e}")),
        }
    });

    let monitor = tokio::spawn(monitor(client.clone(), t0));

    // SOCKS listener: waits for readiness, then binds loopback.
    let (socks_tx, socks_rx) = watch::channel(false);
    if let Ok(mut g) = SOCKS_SHUTDOWN.lock() {
        *g = Some(socks_tx);
    } else {
        return Err("socks shutdown slot poisoned".into());
    }
    let socks_task = tokio::spawn(socks_when_ready(client.clone(), socks_rx));

    let mut sd = shutdown;
    tokio::select! {
        _ = &mut sd => eprintln!("tor-embedded: shutdown requested"),
        _ = monitor => {}
    }

    signal_socks();
    socks_task.abort();
    supervisor.abort();
    if let Ok(mut g) = CLIENT.lock() {
        let _ = g.take();
    }
    Ok(())
}

/// Phase 4 means connected: the SOCKS port is bound and published. Called only
/// after SOCKS_PORT is stored, so Dart never sees connected with port 0.
fn publish_connected() {
    let p = phase_now();
    if p != 0 && p != 5 {
        set_phase(4);
    }
}

async fn socks_when_ready(client: Client, mut shutdown: watch::Receiver<bool>) {
    loop {
        if *shutdown.borrow() {
            return;
        }
        if client.bootstrap_status().ready_for_traffic() {
            break;
        }
        tokio::select! {
            _ = shutdown.changed() => return,
            _ = tokio::time::sleep(Duration::from_millis(250)) => {}
        }
    }

    let listener = match TcpListener::bind(("127.0.0.1", 0)).await {
        Ok(l) => l,
        Err(e) => {
            fail(format!("socks bind failed: {e}"));
            return;
        }
    };
    let port = match listener.local_addr() {
        Ok(a) => a.port(),
        Err(e) => {
            fail(format!("socks local_addr failed: {e}"));
            return;
        }
    };
    SOCKS_PORT.store(port, Ordering::SeqCst);
    publish_connected();
    eprintln!("tor-embedded: socks5 listening on 127.0.0.1:{port}");
    socks::serve(listener, client, shutdown).await;
}

async fn monitor(client: Client, t0: Instant) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut last_log: u64 = 0;
    loop {
        tick.tick().await;
        let p = phase_now();
        if p == 0 || p == 5 {
            return;
        }
        let st = client.bootstrap_status();
        let frac = st.as_frac();

        if st.ready_for_traffic() {
            if p != 4 {
                eprintln!(
                    "tor-embedded: ready for traffic after {:?}",
                    t0.elapsed()
                );
            }
            // Phase 4 (connected) is published by publish_connected(), after the SOCKS port exists.
            continue;
        }

        if t0.elapsed().as_secs() >= BOOTSTRAP_TIMEOUT_SECS {
            fail(format!(
                "bootstrap deadline ({}s) exceeded",
                BOOTSTRAP_TIMEOUT_SECS
            ));
            return;
        }

        set_phase(if frac < 0.8 { 2 } else { 3 });
        if let Some(b) = st.blocked() {
            eprintln!("tor-embedded blocked: {b:?}");
        }
        let el = t0.elapsed().as_secs();
        if el.saturating_sub(last_log) >= 10 {
            eprintln!("tor-embedded: bootstrap frac {:.2} at {el}s", frac);
            last_log = el;
        }
    }
}

#[no_mangle]
pub extern "C" fn tor_embedded_phase() -> *const c_char {
    static CACHE: OnceLock<[CString; 6]> = OnceLock::new();
    let arr = CACHE.get_or_init(|| {
        [
            CString::new("stopped").unwrap(),
            CString::new("starting").unwrap(),
            CString::new("downloading directory").unwrap(),
            CString::new("building circuits").unwrap(),
            CString::new("connected").unwrap(),
            CString::new("failed").unwrap(),
        ]
    });
    arr[phase_now().min(5) as usize].as_ptr()
}

#[no_mangle]
pub extern "C" fn tor_embedded_last_error() -> *const c_char {
    static EMPTY: OnceLock<CString> = OnceLock::new();
    let empty = EMPTY.get_or_init(|| CString::new("").unwrap());
    match LAST_ERROR.lock() {
        Ok(g) => g.as_ref().map(|c| c.as_ptr()).unwrap_or(empty.as_ptr()),
        Err(_) => empty.as_ptr(),
    }
}

#[no_mangle]
pub extern "C" fn tor_embedded_stop() {
    stop_inner();
}

#[no_mangle]
pub extern "C" fn tor_embedded_set_datadir(path: *const c_char) {
    if path.is_null() {
        return;
    }
    let s = unsafe { CStr::from_ptr(path) }.to_string_lossy().into_owned();
    let _ = DATA_DIR.set(s);
}

/// 0 until the SOCKS listener is bound. Android should call this after
/// observing "connected" and then point its HTTP client at 127.0.0.1:port.
#[no_mangle]
pub extern "C" fn tor_embedded_socks_port() -> u16 {
    SOCKS_PORT.load(Ordering::SeqCst)
}