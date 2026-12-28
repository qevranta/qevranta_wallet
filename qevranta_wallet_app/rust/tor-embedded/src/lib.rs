//! tor-embedded: in-process Tor (arti-client) behind a stable C ABI.
//! v8: adds per-session SOCKS5 username/password auth (M2) exposed over the
//! ABI, bounded handshakes with a concurrency cap and timeouts (M4), and the
//! intentional rustls ring-provider allow. The SOCKS5 listener is still bound
//! after ready_for_traffic, the real port is exposed over the ABI, and
//! shutdown is watch-based for both the runtime and the listener.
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
//!   tor_embedded_socks_user()  -> *const c_char  session username
//!   tor_embedded_socks_pass()  -> *const c_char  session password
//!
//! Lifecycle contract: init is refused while a session is active (1..=4).
//! stop() signals shutdown first, so a listener that is still binding cannot
//! publish a port after stop returns. A failed session tears itself down, and
//! while the previous boot thread is still unwinding, init returns 2 with a
//! reason instead of "busy". Credentials are rotated and cached once per
//! session as stable C strings, so the ABI pointers stay valid for the
//! process lifetime and allocate nothing per call.
//!
//! WATCHDOG (M5): the phase getter enforces the boot deadlines -- if phase()
//! reports 1..=3 for 120s before the monitor's first tick, or the monitor's
//! tick clock freezes for 120s during bootstrap, the session is marked
//! failed. This catches hangs the bootstrap deadline cannot (pre-monitor
//! client creation, a dead or starved monitor task). Stop disarms it.
//!
//! SECURITY (M2): the SOCKS5 listener refuses no-auth and requires the
//! per-session credentials, so no other process on the machine can use the
//! wallet's Tor proxy without the username/password exposed over this ABI.

mod socks;

use std::ffi::{c_char, CStr, CString};
use std::io::Write;
use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicU8, Ordering};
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
static LAST_ERROR: Mutex<Option<&'static CStr>> = Mutex::new(None);
static CRED_PTRS: Mutex<Option<(&'static CStr, &'static CStr)>> = Mutex::new(None);
static CLIENT: Mutex<Option<Client>> = Mutex::new(None);
static SHUTDOWN: Mutex<Option<oneshot::Sender<()>>> = Mutex::new(None);
static SOCKS_SHUTDOWN: Mutex<Option<watch::Sender<bool>>> = Mutex::new(None);
static SOCKS_PORT: AtomicU16 = AtomicU16::new(0);
static THREAD_ALIVE: AtomicBool = AtomicBool::new(false);

/// Liveness (M7): millis-timestamp of the last completed phase-4 probe.
/// 0 means no probe has run for this session (or it was reset).
static LAST_PROBE_MS: AtomicU64 = AtomicU64::new(0);

const BOOTSTRAP_TIMEOUT_SECS: u64 = 180;

/// Watchdog (M5). The bootstrap deadline above only fires while the monitor
/// task is alive, so it cannot catch two hang states: a boot thread stuck
/// before the monitor is spawned (runtime/config/client creation), or a
/// monitor task that died or stopped ticking. The watchdog runs inside
/// tor_embedded_phase() -- Dart already polls that twice a second -- and marks
/// the session failed when either state is detected, so the killswitch
/// converges on blocked instead of "connecting" forever.
const WATCHDOG_PRE_MONITOR_SECS: u64 = 120;
const WATCHDOG_HUNG_MONITOR_SECS: u64 = 120;

/// Liveness probe (M7) -- socket-level, deliberately dumb and synchronous.
/// Runs on the caller of `tor_embedded_phase()` (Dart's poll thread), only
/// when phase == connected and at most every PROBE_INTERVAL_SECS. It opens a
/// loopback connection to our own SOCKS port and drives a REAL RFC 1929
/// handshake with deliberately WRONG credentials, then requires the listener
/// to refuse them (0x05 0x02 method-select, then 0x01 0x01 auth-failure).
///
/// Why not just TcpStream::connect? The kernel completes loopback connects
/// from the accept backlog even when the accept loop is dead, so a bare
/// connect passes while wedged. Forcing the listener to PARSE the greeting,
/// offer userpass auth and reject the bad pair proves: listener bound, accept
/// loop pumping, handshake parser running on a live runtime.
///
/// Wrong credentials mean the probe never opens a tunnel, holds no
/// handshake-slot permit beyond the refusal, and learns nothing it did not
/// already know. Failure (connect refused, timeout, wrong reply) means the
/// route is unusable: `fail()` is called, phase flips to failed, and the
/// Dart-side killswitch engages before the next sync.
const PROBE_INTERVAL_SECS: u64 = 15;
const PROBE_TIMEOUT_SECS: u64 = 3;

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Returns true when it forced the session to failed. Called from
/// tor_embedded_phase() only.
fn liveness_tick() -> bool {
    if phase_now() != 4 {
        return false;
    }
    let port = SOCKS_PORT.load(Ordering::SeqCst);
    if port == 0 {
        // connected without a port should be impossible (publish_connected
        // runs after the port store), but fail loudly if it ever happens.
        fail("connected phase with no SOCKS port".into());
        return true;
    }
    // Claim the probe slot atomically. swap() replaces the timestamp while
    // returning the previous one, so two concurrent phase() pollers cannot
    // both see 0 and double-probe: whoever swaps last sees a recent value
    // and restores it, conceding the interval.
    let now = now_millis();
    let last = LAST_PROBE_MS.swap(now, Ordering::SeqCst);
    if last != 0 && now.saturating_sub(last) < PROBE_INTERVAL_SECS * 1000 {
        // Another poller claimed this interval: throttled. (swap means our
        // own store happened first, so undo by restoring the older value.)
        LAST_PROBE_MS.store(last, Ordering::SeqCst);
        return false;
    }

    let ok = probe_listener(port);
    if !ok {
        fail("socks listener unresponsive".into());
    }
    ok
}

/// A short-circuit reply timeout inside the synchronous handshake.
const PROBE_DEADLINE: Duration = Duration::from_secs(PROBE_TIMEOUT_SECS);

fn probe_listener(port: u16) -> bool {
    let addr = SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port));
    let deadline = Instant::now() + PROBE_DEADLINE;
    let mut s = match TcpStream::connect_timeout(&addr, PROBE_DEADLINE) {
        Ok(s) => s,
        Err(_) => return false,
    };
    let _ = s.set_read_timeout(Some(PROBE_DEADLINE));
    let _ = s.set_write_timeout(Some(PROBE_DEADLINE));

    // Greeting: VER=5, 1 method, userpass (0x02).
    if s.write_all(&[0x05, 0x01, 0x02]).is_err() {
        return false;
    }
    // Method select must be VER=5, userpass. A dead listener gives EOF or
    // nothing before the deadline instead.
    let mut sel = [0u8; 2];
    if read_until(&mut s, &mut sel, deadline) {
        return false;
    }
    if sel != [0x05, 0x02] {
        return false;
    }
    // RFC 1929 sub-negotiation with a pair that can never be right.
    // u/p chosen so the length fields and the 0x01 sub-version are explicit.
    let bad_user = b"probe";
    let bad_pass = b"probe-not-real";
    let mut sub = Vec::with_capacity(3 + bad_user.len() + bad_pass.len());
    sub.push(0x01);
    sub.push(bad_user.len() as u8);
    sub.extend_from_slice(bad_user);
    sub.push(bad_pass.len() as u8);
    sub.extend_from_slice(bad_pass);
    if s.write_all(&sub).is_err() {
        return false;
    }
    // Auth verdict must be VER_AUTH(0x01), failure(0x01): the listener parsed
    // the lengths, compared against the real session pair, and refused.
    let mut verdict = [0u8; 2];
    if read_until(&mut s, &mut verdict, deadline) {
        return false;
    }
    verdict == [0x01, 0x01]
}

/// Blocking read that gives up at `deadline`. Returns true on EOF/timeout/error.
fn read_until(s: &mut TcpStream, buf: &mut [u8], deadline: Instant) -> bool {
    let mut filled = 0;
    while filled < buf.len() {
        match deadline.checked_duration_since(Instant::now()) {
            Some(left) => {
                let _ = s.set_read_timeout(Some(left));
                match std::io::Read::read(s, &mut buf[filled..]) {
                    Ok(0) => return true, // EOF
                    Ok(n) => filled += n,
                    Err(_) => return true,
                }
            }
            None => return true, // out of time
        }
    }
    false
}

/// When this session's init happened. Cleared meaning "not booting".
static INIT_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Millis-since-init of the last monitor tick. 0 until the monitor starts.
static MONITOR_TICK_MS: AtomicU64 = AtomicU64::new(0);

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

/// Moves the phase only while it is in `from`. A late writer can no longer
/// overwrite connected (4) or failed (5), and stopped (0) stays stopped.
fn move_phase(from: std::ops::RangeInclusive<u8>, to: u8) {
    let mut cur = PHASE.load(Ordering::SeqCst);
    while from.contains(&cur) {
        match PHASE.compare_exchange(cur, to, Ordering::SeqCst, Ordering::SeqCst) {
            Ok(_) => return,
            Err(actual) => cur = actual,
        }
    }
}

/// Asks the running session to shut down without waiting. Safe from any
/// thread, including the phase getter.
fn request_teardown() {
    signal_socks();
    if let Ok(mut g) = SHUTDOWN.lock() {
        if let Some(tx) = g.take() {
            let _ = tx.send(());
        }
    }
}

fn fail(msg: String) {
    eprintln!("tor-embedded FAIL: {msg}");
    // Leaked on purpose: the ABI hands out this pointer, and a caller may read
    // it after the lock is released. One small string per failure is bounded.
    let c = CString::new(msg.replace('\0', " ")).unwrap_or_default();
    let leaked: &'static CStr = Box::leak(c.into_boxed_c_str());
    if let Ok(mut g) = LAST_ERROR.lock() {
        *g = Some(leaked);
    }
    set_phase(5);
    request_teardown();
}

fn clear_error() {
    if let Ok(mut g) = LAST_ERROR.lock() {
        *g = None;
    }
}

/// Watchdog (M5). Returns true when it forced the session to failed. Called
/// from tor_embedded_phase() only: that is Dart's poll path, so nobody pays
/// for it while the session is healthy. Checks the states the bootstrap
/// deadline cannot see:
///   - boot thread alive but no monitor tick ever arrived: stuck in runtime
///     build, config build, or client create, all before supervision starts
///   - monitor ticked once but went silent while the phase is still booting:
///     the monitor task died or stalled (tokio starvation, panicked task).
/// Phase 4 (connected) passes unconditionally: the listener and monitor are
/// attached to the live client, and both teardown paths zero this clock.
fn watchdog_tick() -> bool {
    let p = phase_now();
    if !(1..=3).contains(&p) {
        return false;
    }
    let started = match INIT_AT.lock() {
        Ok(g) => match g.as_ref() {
            Some(t) => *t,
            None => return false,
        },
        Err(_) => return false,
    };
    let elapsed = started.elapsed();

    let ticks_ms = MONITOR_TICK_MS.load(Ordering::SeqCst);
    let msg = if ticks_ms == 0 {
        if elapsed >= Duration::from_secs(WATCHDOG_PRE_MONITOR_SECS) {
            Some(format!(
            "watchdog: no bootstrap progress for {WATCHDOG_PRE_MONITOR_SECS}s (stuck before monitor start)"
        ))
        } else {
            None
        }
    } else {
        // The monitor zeroes its tick clock only at connected/failed, and
        // phase 1..=3 means those teardown paths have not run, so a clock
        // frozen at a nonzero value means the monitor stopped ticking.
        let hung = elapsed.as_millis() as u64 >= ticks_ms + WATCHDOG_HUNG_MONITOR_SECS * 1000;
        if hung {
            Some(format!(
            "watchdog: monitor stopped reporting for over {WATCHDOG_HUNG_MONITOR_SECS}s during bootstrap"
        ))
        } else {
            None
        }
    };
    match msg {
        Some(m) => {
            fail(m);
            true
        }
        None => false,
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
    request_teardown();
    set_phase(0);
    if let Ok(mut g) = INIT_AT.lock() {
        *g = None;
    }
    SOCKS_PORT.store(0, Ordering::SeqCst);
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
    stop_inner();
    if THREAD_ALIVE.load(Ordering::SeqCst) {
        // The old boot thread did not unwind in time. Refuse with a reason;
        // returning "busy" here would make the wrapper report "stopped".
        fail("previous Tor session is still shutting down; try again shortly".into());
        return 2;
    }
    clear_error();
    // New session: fresh credentials, cached as stable C strings.
    socks::rotate_creds();
    cache_creds();
    // Watchdog (M5): arm the init clock and clear the monitor clock.
    if let Ok(mut g) = INIT_AT.lock() {
        *g = Some(Instant::now());
    }
    MONITOR_TICK_MS.store(0, Ordering::SeqCst);
    // Liveness (M7): fresh throttle for the new session.
    LAST_PROBE_MS.store(0, Ordering::SeqCst);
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

/// One credential pair per session, leaked once, so the ABI pointers stay
/// valid for the process lifetime. Bounded: one pair per init.
fn cache_creds() {
    fn leak(s: String) -> &'static CStr {
        Box::leak(CString::new(s).unwrap_or_default().into_boxed_c_str())
    }
    let pair = (leak(socks::user()), leak(socks::pass()));
    if let Ok(mut g) = CRED_PTRS.lock() {
        *g = Some(pair);
    }
}

async fn run(shutdown: oneshot::Receiver<()>) -> Result<(), String> {
    let runtime = TokioRustlsRuntime::current()
        .map_err(|e| format!("no tor runtime context: {e}"))?;
    // ring is what arti 0.48 uses internally; keeping a single crypto provider
    // in the process. The deprecation warns about post-quantum support, which
    // arti 0.48 does not use; revisit when arti moves off ring.
    #[allow(deprecated)]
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
    let boot_abort = boot.abort_handle();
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

    let mut monitor = tokio::spawn(monitor(client.clone(), t0));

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
        _ = &mut monitor => {}
    }

    signal_socks();
    socks_task.abort();
    supervisor.abort();
    boot_abort.abort();
    monitor.abort();
    Ok(())
}

/// Phase 4 means connected: the SOCKS port is bound and published. Called only
/// after SOCKS_PORT is stored, so Dart never sees connected with port 0.
fn publish_connected() {
    move_phase(1..=3, 4);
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
    // stop() may have run while we were binding. If so, withdraw the port.
    if *shutdown.borrow() {
        SOCKS_PORT.store(0, Ordering::SeqCst);
        return;
    }
    publish_connected();
    eprintln!("tor-embedded: socks5 listening on 127.0.0.1:{port}");
    socks::serve(listener, client, shutdown).await;
}

async fn monitor(client: Client, t0: Instant) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    let mut last_log: u64 = 0;
    loop {
        tick.tick().await;
        // Watchdog (M5): heartbeat. Millis since init, so the watchdog's
        // frozen-clock math in watchdog_tick() stays consistent.
        if let Ok(g) = INIT_AT.lock() {
            if let Some(t) = g.as_ref() {
                MONITOR_TICK_MS.store(t.elapsed().as_millis() as u64, Ordering::SeqCst);
            }
        }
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

        move_phase(1..=3, if frac < 0.8 { 2 } else { 3 });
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
    // Boot watchdog (M5) for phases 1..=3, liveness probe (M7) for phase 4.
    // The poll path is the only place either needs to run: Dart already
    // polls twice a second, so no extra timer thread exists to keep honest.
    if !watchdog_tick() {
        liveness_tick();
    }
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
    match LAST_ERROR.lock() {
        Ok(g) => match *g {
            Some(c) => c.as_ptr(),
            None => c"".as_ptr(),
        },
        Err(_) => c"".as_ptr(),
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

/// 0 until the SOCKS listener is bound. Call after observing "connected",
/// then point the HTTP client at 127.0.0.1:port with the session credentials
/// from tor_embedded_socks_user()/tor_embedded_socks_pass().
#[no_mangle]
pub extern "C" fn tor_embedded_socks_port() -> u16 {
    SOCKS_PORT.load(Ordering::SeqCst)
}

#[no_mangle]
pub extern "C" fn tor_embedded_socks_user() -> *const c_char {
    match CRED_PTRS.lock() {
        Ok(g) => match *g {
            Some((u, _)) => u.as_ptr(),
            None => c"".as_ptr(),
        },
        Err(_) => c"".as_ptr(),
    }
}

#[no_mangle]
pub extern "C" fn tor_embedded_socks_pass() -> *const c_char {
    match CRED_PTRS.lock() {
        Ok(g) => match *g {
            Some((_, p)) => p.as_ptr(),
            None => c"".as_ptr(),
        },
        Err(_) => c"".as_ptr(),
    }
}