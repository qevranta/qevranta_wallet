//! Desktop Tor: runs the bundled `arti` binary as a child process and reports
//! its state to the UI.
//!
//! Rules this module keeps:
//! - Only the current child can change the phase. Every start and stop bumps a
//!   generation number, and output from an older child is ignored.
//! - Both pipes are drained until EOF for the whole life of the child. A pipe
//!   nobody reads fills up and blocks arti.
//! - The phase is checked against the child on every poll. A child that has
//!   exited is reported as failed, never as connected, and the next start
//!   replaces it.
//! - A stale PID file is acted on only when the process at that PID is arti.
//!
//! The SOCKS5 endpoint is localhost:9052. It was chosen to avoid Tor Browser's
//! 9150 and the system tor's 9050. Android uses tor_embedded_abi instead.

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Mutex, MutexGuard};
use std::thread;

#[cfg(windows)]
use std::os::windows::process::CommandExt;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// The SOCKS5 port the wallet's node traffic uses.
pub const TOR_SOCKS_PORT: u16 = 9052;

/// Where arti's config, cache and state live. Local (non-roaming) data dir:
/// a privacy wallet must not roam Tor state across machines.
pub fn tor_dir() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("zecnero_wallet")
        .join("tor")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Stopped,
    Starting,
    Directory,
    Circuits,
    Connected,
    Failed,
}

fn label(p: Phase) -> &'static str {
    match p {
        Phase::Stopped => "stopped",
        Phase::Starting => "starting",
        Phase::Directory => "downloading directory",
        Phase::Circuits => "building circuits",
        Phase::Connected => "connected",
        Phase::Failed => "failed",
    }
}

struct State {
    /// Bumped on every start and stop. A reader from an older child compares
    /// its own value with this and does nothing when they differ.
    generation: u64,
    phase: Phase,
    child: Option<Child>,
}

static STATE: Mutex<State> = Mutex::new(State {
    generation: 0,
    phase: Phase::Stopped,
    child: None,
});

/// Serialises start and stop, so two callers never run two children at once.
static LIFECYCLE: Mutex<()> = Mutex::new(());

fn lock_state() -> MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|p| p.into_inner())
}

fn lock_lifecycle() -> MutexGuard<'static, ()> {
    LIFECYCLE.lock().unwrap_or_else(|p| p.into_inner())
}

fn pidfile() -> PathBuf {
    tor_dir().join("arti.pid")
}

#[cfg(windows)]
fn kill_pid(pid: u32) {
    let pid_arg = pid.to_string();
    let _ = Command::new("taskkill")
        .args(["/F", "/T", "/PID", pid_arg.as_str()])
        .creation_flags(CREATE_NO_WINDOW)
        .output();
}

#[cfg(not(windows))]
fn kill_pid(pid: u32) {
    let pid_arg = pid.to_string();
    let _ = Command::new("kill").args(["-9", pid_arg.as_str()]).output();
}

/// True only when the process at `pid` is arti. A PID left in the file before a
/// reboot can belong to any program now, so the name is checked before a kill.
#[cfg(windows)]
fn is_our_arti(pid: u32) -> bool {
    let filter = format!("PID eq {pid}");
    Command::new("tasklist")
        .args(["/FI", filter.as_str(), "/FO", "CSV", "/NH"])
        .creation_flags(CREATE_NO_WINDOW)
        .output()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .to_ascii_lowercase()
                .contains("\"arti.exe\"")
        })
        .unwrap_or(false)
}

#[cfg(not(windows))]
fn is_our_arti(pid: u32) -> bool {
    let pid_arg = pid.to_string();
    Command::new("ps")
        .args(["-p", pid_arg.as_str(), "-o", "comm="])
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("arti"))
        .unwrap_or(false)
}

/// Startup recovery: an arti left running by a killed earlier session still
/// holds the SOCKS port. Kill it only if it really is arti.
fn cleanup_stale() {
    let path = pidfile();
    if let Ok(s) = std::fs::read_to_string(&path) {
        if let Ok(pid) = s.trim().parse::<u32>() {
            if is_our_arti(pid) {
                kill_pid(pid);
            }
        }
    }
    let _ = std::fs::remove_file(&path);
}

/// Notices a child that has exited, or whose state cannot be read. Marks the
/// phase failed and drops the handle, so the next start replaces the child.
fn reap_exited(st: &mut State) {
    let exited = match st.child.as_mut() {
        None => return,
        Some(c) => match c.try_wait() {
            Ok(None) => false,
            Ok(Some(_)) => true,
            Err(_) => {
                let _ = c.kill();
                true
            }
        },
    };
    if exited {
        st.child = None;
        st.phase = Phase::Failed;
        let _ = std::fs::remove_file(pidfile());
    }
}

/// Applies a phase from the child with generation `gen`, if that child is
/// still the current one.
fn set_phase_for_gen(gen: u64, next: Phase) {
    let mut st = lock_state();
    if st.generation != gen || st.child.is_none() {
        return;
    }
    // Once connected, only the child's exit changes the state. A late log line
    // must not move the UI back to "building circuits".
    if st.phase == Phase::Connected && next != Phase::Connected {
        return;
    }
    st.phase = next;
}

/// A pipe closed for the child with generation `gen`. The child has exited or
/// is unusable: kill what is left, mark the phase failed, and let the next
/// start begin afresh. Ignored when that child is no longer current.
fn child_gone(gen: u64) {
    let _life = lock_lifecycle();
    let child = {
        let mut st = lock_state();
        if st.generation != gen {
            return;
        }
        st.phase = Phase::Failed;
        st.child.take()
    };
    if let Some(mut c) = child {
        let _ = c.kill();
        let _ = c.wait();
    }
    let _ = std::fs::remove_file(pidfile());
}

/// Reads one pipe until EOF. Keeps reading for the whole life of the child, so
/// arti never blocks on a full pipe.
fn watch_pipe<R: Read + Send + 'static>(pipe: R, gen: u64) {
    thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut line = Vec::new();
        loop {
            line.clear();
            match reader.read_until(b'\n', &mut line) {
                Ok(0) => break,
                Ok(_) => {
                    let text = String::from_utf8_lossy(&line);
                    if let Some(p) = classify(&text) {
                        set_phase_for_gen(gen, p);
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        child_gone(gen);
    });
}

pub fn init_tor(arti_bin: String) -> Result<(), String> {
    let _life = lock_lifecycle();

    {
        let mut st = lock_state();
        reap_exited(&mut st);
        if st.child.is_some() {
            return Ok(()); // already running and healthy
        }
    }

    cleanup_stale();

    let dir = tor_dir();
    std::fs::create_dir_all(dir.join("cache")).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(dir.join("state")).map_err(|e| e.to_string())?;

    let cache_fs = dir.join("cache").to_string_lossy().replace('\\', "/");
    let state_fs = dir.join("state").to_string_lossy().replace('\\', "/");
    let cfg_path = dir.join("arti.toml");
    let cfg = format!(
        "[storage]\ncache_dir = \"{cache_fs}\"\nstate_dir = \"{state_fs}\"\n"
    );
    std::fs::write(&cfg_path, cfg).map_err(|e| e.to_string())?;

    let mut cmd = Command::new(&arti_bin);
    cmd.arg("proxy")
        .arg("-c")
        .arg(&cfg_path)
        .arg("-p")
        .arg(TOR_SOCKS_PORT.to_string())
        .arg("-d")
        .arg("0")
        .arg("-l")
        .arg("info")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        cmd.creation_flags(CREATE_NO_WINDOW);
    }

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("failed to spawn arti ({arti_bin}): {e}"))?;

    let (stdout, stderr) = match (child.stdout.take(), child.stderr.take()) {
        (Some(o), Some(e)) => (o, e),
        _ => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("arti started without its output pipes".into());
        }
    };

    // Recorded so the next launch can clean up if this process dies first.
    let _ = std::fs::write(pidfile(), child.id().to_string());

    let gen = {
        let mut st = lock_state();
        st.generation += 1;
        st.phase = Phase::Starting;
        st.child = Some(child);
        st.generation
    };

    watch_pipe(stdout, gen);
    watch_pipe(stderr, gen);
    Ok(())
}

/// The current phase. Checks the child first, so an exited arti reads as
/// "failed" and never as "connected".
pub fn tor_phase() -> String {
    let mut st = lock_state();
    reap_exited(&mut st);
    label(st.phase).to_string()
}

pub fn stop_tor() {
    let _life = lock_lifecycle();
    let child = {
        let mut st = lock_state();
        // Readers from the child being stopped are ignored from now on.
        st.generation += 1;
        st.phase = Phase::Stopped;
        st.child.take()
    };
    if let Some(mut c) = child {
        let _ = c.kill();
        let _ = c.wait();
    }
    let _ = std::fs::remove_file(pidfile());
}

/// Maps one line of arti's log to a phase. Case-insensitive, tolerant of
/// differences between arti versions. Both pipes feed this.
fn classify(line: &str) -> Option<Phase> {
    let l = line.to_ascii_lowercase();
    if l.contains("sufficiently bootstrapped")
        || l.contains("bootstrapped: done")
        || l.contains("bootstrap status: 100")
        || l.contains("proxy now functional")
        || l.contains("listening on 127.0.0.1")
        || l.contains("listening on ::1")
    {
        Some(Phase::Connected)
    } else if l.contains("microdescriptors")
        || l.contains("fetching consensus")
        || l.contains("certificates")
        || l.contains("downloading directory")
    {
        Some(Phase::Directory)
    } else if l.contains("circuit")
        || l.contains("guard")
        || l.contains("directory is complete")
        || l.contains("bootstrapped")
    {
        Some(Phase::Circuits)
    } else {
        None
    }
}