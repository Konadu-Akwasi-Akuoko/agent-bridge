//! Small shared helpers: time, random ids, paths.
use std::io::Read;
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

/// Wall-clock seconds since the Unix epoch. Wall clock on purpose: sleep counts toward deadlines.
pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .expect("read /dev/urandom");
    b
}

pub fn hex_id(prefix: &str, bytes: usize) -> String {
    let raw = random_bytes::<16>();
    let hex: String = raw[..bytes.min(16)].iter().map(|b| format!("{b:02x}")).collect();
    format!("{prefix}{hex}")
}

/// Six-character pairing code without look-alike characters.
pub fn pairing_code() -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    random_bytes::<6>().iter().map(|b| ALPHABET[*b as usize % ALPHABET.len()] as char).collect()
}

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// Private state folder, outside every project. AGENT_BRIDGE_HOME overrides it (tests).
pub fn data_dir() -> PathBuf {
    std::env::var_os("AGENT_BRIDGE_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home().join("Library/Application Support/agent-bridge"))
}

pub fn codex_home() -> PathBuf {
    std::env::var_os("CODEX_HOME").map(PathBuf::from).unwrap_or_else(|| home().join(".codex"))
}

/// Canonical project scope: the nearest folder holding `.git` (a worktree's `.git` file counts, so
/// each worktree is its own scope), otherwise the folder itself. Symlinks are resolved first.
pub fn project_root(cwd: &str) -> String {
    let start = std::fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
    let mut dir = Some(start.as_path());
    while let Some(d) = dir {
        if d.join(".git").exists() {
            return d.to_string_lossy().into_owned();
        }
        dir = d.parent();
    }
    start.to_string_lossy().into_owned()
}

pub fn hhmm(ts: i64) -> String {
    // Local time without a date crate: ask the system once per call (only used in human text).
    let out = std::process::Command::new("date").args(["-r", &ts.to_string(), "+%H:%M"]).output();
    match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => format!("t={ts}"),
    }
}

pub fn human_secs(s: i64) -> String {
    if s <= 0 {
        return "0m".into();
    }
    let (h, m) = (s / 3600, (s % 3600) / 60);
    if h > 0 { format!("{h}h{m:02}m") } else { format!("{m}m") }
}
