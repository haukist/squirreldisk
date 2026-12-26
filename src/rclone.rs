//! rclone: locating the binary, installing it into our data folder, and
//! managing its accounts ("remotes") through `rclone config`.

use crate::scan::remote::hide_console;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Mutex;

static BIN: Mutex<Option<PathBuf>> = Mutex::new(None);

fn exe_name() -> &'static str {
    if cfg!(windows) { "rclone.exe" } else { "rclone" }
}

/// Where SquirrelDisk keeps its own copy of rclone.
pub fn managed_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("SQD_RCLONE_HOME") {
        return Some(PathBuf::from(d));
    }
    crate::settings::config_dir().map(|d| d.join("bin"))
}

/// Folders searched besides `PATH`: apps started from the Finder or a desktop
/// launcher often get a minimal `PATH` without Homebrew, Scoop and friends.
fn extra_dirs() -> Vec<PathBuf> {
    let home = crate::settings::home_dir().unwrap_or_default();
    let mut v = Vec::new();
    #[cfg(windows)]
    {
        if let Some(l) = std::env::var_os("LOCALAPPDATA") {
            v.push(PathBuf::from(l).join("Microsoft\\WinGet\\Links"));
        }
        v.push(home.join("scoop\\shims"));
        v.push(PathBuf::from("C:\\ProgramData\\chocolatey\\bin"));
    }
    #[cfg(not(windows))]
    {
        for d in ["/opt/homebrew/bin", "/usr/local/bin", "/usr/bin", "/snap/bin", "/opt/local/bin"] {
            v.push(PathBuf::from(d));
        }
        v.push(home.join(".local/bin"));
        v.push(home.join("bin"));
    }
    v
}

/// In portable mode rclone's accounts live in our folder too, unless the
/// user already points rclone somewhere with `RCLONE_CONFIG`.
fn config_file() -> Option<PathBuf> {
    if std::env::var_os("RCLONE_CONFIG").is_some() {
        return None;
    }
    crate::settings::portable_dir().map(|d| d.join("rclone.conf"))
}

fn find() -> Option<PathBuf> {
    let managed = || managed_dir().map(|d| d.join(exe_name())).filter(|f| f.is_file());
    // a portable install prefers the copy it carries along
    if crate::settings::portable_dir().is_some() {
        if let Some(f) = managed() {
            return Some(f);
        }
    }
    // SQD_NO_SYSTEM_RCLONE=1 pretends rclone isn't installed (testing the installer)
    if std::env::var_os("SQD_NO_SYSTEM_RCLONE").is_none() {
        let path = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect::<Vec<_>>()).unwrap_or_default();
        for d in path.into_iter().chain(extra_dirs()) {
            let f = d.join(exe_name());
            if f.is_file() {
                return Some(f);
            }
        }
    }
    managed()
}

/// The rclone executable, if there is one.
pub fn bin() -> Option<PathBuf> {
    let mut b = BIN.lock().unwrap();
    if b.as_ref().is_none_or(|p| !p.is_file()) {
        *b = find();
    }
    b.clone()
}

/// Forget the cached location (after installing).
pub fn rescan() {
    *BIN.lock().unwrap() = None;
}

/// `rclone` ready to run (falls back to the bare name, which fails cleanly).
pub fn command() -> Command {
    let mut c = Command::new(bin().unwrap_or_else(|| PathBuf::from("rclone")));
    if let Some(f) = config_file() {
        c.env("RCLONE_CONFIG", f);
    }
    hide_console(&mut c);
    c
}

pub fn available() -> bool {
    bin().is_some() && command().arg("version").stdout(Stdio::null()).stderr(Stdio::null()).status().map(|s| s.success()).unwrap_or(false)
}

// ---------------------------------------------------------------------------
// accounts

#[derive(Clone, Debug, Default)]
pub struct Remote {
    pub name: String,
    pub kind: String,
    pub params: Vec<(String, String)>,
}

impl Remote {
    pub fn param(&self, k: &str) -> Option<&str> {
        self.params.iter().find(|(a, _)| a == k).map(|(_, v)| v.as_str())
    }
}

/// All configured remotes, from `rclone config dump`.
pub fn remotes() -> Vec<Remote> {
    let Ok(o) = command().args(["config", "dump"]).stdin(Stdio::null()).stderr(Stdio::null()).output() else {
        return Vec::new();
    };
    let Ok(serde_json::Value::Object(map)) = serde_json::from_slice::<serde_json::Value>(&o.stdout) else {
        return Vec::new();
    };
    let mut v: Vec<Remote> = map
        .into_iter()
        .map(|(name, cfg)| {
            let mut r = Remote { name, ..Default::default() };
            if let serde_json::Value::Object(cfg) = cfg {
                for (k, val) in cfg {
                    let s = match val {
                        serde_json::Value::String(s) => s,
                        other => other.to_string(),
                    };
                    if k == "type" {
                        r.kind = s;
                    } else {
                        r.params.push((k, s));
                    }
                }
            }
            r
        })
        .collect();
    v.sort_by_key(|r| r.name.to_lowercase());
    v
}

pub fn valid_name(n: &str) -> bool {
    !n.is_empty() && !n.starts_with('-') && !n.starts_with(' ') && n.chars().all(|c| c.is_alphanumeric() || "_-. @".contains(c)) && !n.ends_with(' ')
}

/// Returns whether a remote path argument is safe to pass to `rclone`.
pub fn valid_remote_path(p: &str) -> bool {
    !p.is_empty() && !p.starts_with('-') && !p.chars().any(|c| c.is_control())
}

/// Opens a terminal running the interactive `rclone config`, for providers
/// and options the built-in forms don't cover.
pub fn open_config_terminal() -> Result<(), String> {
    let bin = bin().ok_or("rclone is not installed")?;
    let conf: Vec<String> = config_file().map(|f| vec!["--config".into(), f.to_string_lossy().into_owned()]).unwrap_or_default();
    #[cfg(target_os = "macos")]
    {
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
        // a .command file opens in Terminal without needing Automation permission
        let dir = crate::settings::config_dir()
            .map(|d| d.join("run"))
            .unwrap_or_else(|| std::env::temp_dir().join(format!("squirreldisk-run-{}", std::process::id())));
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(|e| e.to_string())?;
        let _ = std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700));
        let f = dir.join("squirreldisk-rclone-config.command");
        let _ = std::fs::remove_file(&f);
        let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
        let extra: String = conf.iter().map(|a| format!(" {}", q(a))).collect();
        let script = format!("#!/bin/sh\nclear\n{} config{extra}\n", q(&bin.to_string_lossy()));
        let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o700).open(&f).map_err(|e| e.to_string())?;
        file.write_all(script.as_bytes()).map_err(|e| e.to_string())?;
        drop(file);
        Command::new("open").arg(&f).spawn().map(|_| ()).map_err(|e| e.to_string())
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_CONSOLE: u32 = 0x0000_0010;
        Command::new(&bin)
            .arg("config")
            .args(&conf)
            .creation_flags(CREATE_NEW_CONSOLE)
            .spawn()
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let b = bin.to_string_lossy().to_string();
        let tries: [(&str, &[&str]); 7] = [
            ("x-terminal-emulator", &["-e"]),
            ("gnome-terminal", &["--"]),
            ("konsole", &["-e"]),
            ("xfce4-terminal", &["-x"]),
            ("kitty", &[]),
            ("alacritty", &["-e"]),
            ("xterm", &["-e"]),
        ];
        for (term, pre) in tries {
            if Command::new(term).args(pre).arg(&b).arg("config").args(&conf).spawn().is_ok() {
                return Ok(());
            }
        }
        Err("no terminal emulator found — run `rclone config` in a terminal".into())
    }
}

// ---------------------------------------------------------------------------
// background tasks (config create / update / reconnect, installs)

#[cfg(feature = "gui")]
pub use tasks::*;

#[cfg(feature = "gui")]
mod tasks {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::Arc;

    #[derive(Default)]
    pub struct Task {
        pub done: AtomicBool,
        pub error: Mutex<Option<String>>,
        /// Bytes downloaded / total, for the installer.
        pub got: AtomicU64,
        pub total: AtomicU64,
        /// Sign-in URL printed by rclone during an OAuth flow.
        pub link: Mutex<Option<String>>,
        cancel: AtomicBool,
        child: Mutex<Option<std::process::Child>>,
    }

    impl Task {
        pub fn finished(&self) -> Option<Result<(), String>> {
            if !self.done.load(Ordering::Acquire) {
                return None;
            }
            Some(match self.error.lock().unwrap().clone() {
                Some(e) => Err(e),
                None => Ok(()),
            })
        }
        pub fn cancel(&self) {
            self.cancel.store(true, Ordering::Release);
            if let Some(c) = self.child.lock().unwrap().as_mut() {
                let _ = c.kill();
            }
        }
        fn finish(&self, r: Result<(), String>, ctx: &eframe::egui::Context) {
            if let Err(e) = r {
                *self.error.lock().unwrap() = Some(e);
            }
            self.done.store(true, Ordering::Release);
            ctx.request_repaint();
        }
    }

    /// Runs `rclone <args>` in the background. OAuth providers open the
    /// browser and block until the user has signed in.
    pub fn run(args: Vec<String>, ctx: eframe::egui::Context) -> Arc<Task> {
        let task = Arc::new(Task::default());
        let t = task.clone();
        std::thread::spawn(move || {
            let r = run_blocking(&t, &args);
            t.finish(r, &ctx);
        });
        task
    }

    /// Several rclone commands in a row, stopping at the first failure.
    pub fn run_all(steps: Vec<Vec<String>>, ctx: eframe::egui::Context) -> Arc<Task> {
        let task = Arc::new(Task::default());
        let t = task.clone();
        std::thread::spawn(move || {
            let mut r = Ok(());
            for s in &steps {
                r = run_blocking(&t, s);
                if r.is_err() {
                    break;
                }
            }
            t.finish(r, &ctx);
        });
        task
    }

    fn run_blocking(t: &Task, args: &[String]) -> Result<(), String> {
        let mut c = command();
        c.args(args).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = c.spawn().map_err(|e| format!("cannot run rclone: {e}"))?;
        // any question left gets its default answer
        if let Some(mut si) = child.stdin.take() {
            std::thread::spawn(move || {
                for _ in 0..32 {
                    if si.write_all(b"\n").is_err() {
                        break;
                    }
                }
            });
        }
        let mut out = child.stdout.take();
        let mut err = child.stderr.take();
        let h1 = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(o) = out.as_mut() {
                let _ = o.read_to_string(&mut s);
            }
            s
        });
        let link = Arc::new(Mutex::new(None::<String>));
        let l2 = link.clone();
        let h2 = std::thread::spawn(move || {
            let mut s = String::new();
            if let Some(e) = err.take() {
                use std::io::BufRead;
                for line in std::io::BufReader::new(e).lines().map_while(Result::ok) {
                    if let Some(i) = line.find("http://127.0.0.1:") {
                        let token = line[i..].split_whitespace().next().unwrap_or("");
                        let url = token.trim_matches(|c: char| matches!(c, '"' | '\'' | ')' | ']' | '(' | '[' | '.' | ','));
                        if crate::ui::app::valid_open_url(url) {
                            *l2.lock().unwrap() = Some(url.to_string());
                        }
                    }
                    s.push_str(&line);
                    s.push('\n');
                }
            }
            s
        });
        *t.child.lock().unwrap() = Some(child);
        let status = loop {
            if let Some(l) = link.lock().unwrap().clone() {
                t.link.lock().unwrap().get_or_insert(l);
            }
            if let Some(c) = t.child.lock().unwrap().as_mut() {
                if let Ok(Some(st)) = c.try_wait() {
                    break st;
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(80));
        };
        t.child.lock().unwrap().take();
        let so = h1.join().unwrap_or_default();
        let se = h2.join().unwrap_or_default();
        if t.cancel.load(Ordering::Acquire) {
            return Err("cancelled".into());
        }
        if status.success() {
            Ok(())
        } else {
            Err(last_error(&se, &so))
        }
    }

    /// The most useful line of rclone's output, without log noise.
    pub(crate) fn last_error(stderr: &str, stdout: &str) -> String {
        let clean = |l: &str| -> String {
            let mut l = l.trim();
            // "2026/09/28 12:14:28 "
            if l.len() > 20 && l.as_bytes()[4] == b'/' && l.as_bytes()[10] == b' ' {
                l = &l[20..];
            }
            for lv in ["CRITICAL: ", "ERROR : ", "NOTICE: ", "INFO  : "] {
                l = l.strip_prefix(lv).unwrap_or(l);
            }
            for cut in ["last error was: ", "api error "] {
                if let Some(i) = l.rfind(cut) {
                    l = &l[i + cut.len()..];
                }
            }
            l.trim_start_matches("Failed to ").to_string()
        };
        let lines: Vec<&str> = stderr.lines().chain(stdout.lines()).filter(|l| !l.trim().is_empty()).collect();
        let rank = |l: &str| {
            if l.contains("CRITICAL") {
                3
            } else if l.contains("ERROR") {
                2
            } else if l.contains("Failed") || l.contains("error") {
                1
            } else {
                0
            }
        };
        let best = lines.iter().enumerate().max_by_key(|(i, l)| (rank(l), *i)).map(|(_, l)| clean(l));
        let mut e = best.unwrap_or_else(|| "rclone failed".into());
        if e.chars().count() > 240 {
            e = e.chars().take(240).collect::<String>() + "…";
        }
        e
    }

    // -----------------------------------------------------------------------
    // installer: official build from downloads.rclone.org, checksum-verified

    const DL: &str = "https://downloads.rclone.org";
    const MAX_RCLONE_ZIP_BYTES: u64 = 256 * 1024 * 1024;
    const MAX_UNZIP_BYTES: usize = 256 * 1024 * 1024;

    pub(crate) fn valid_rclone_version(v: &str) -> bool {
        if !v.starts_with('v') || v.len() > 20 {
            return false;
        }
        let mut parts = v[1..].split('.');
        let mut count = 0usize;
        for part in &mut parts {
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return false;
            }
            count += 1;
        }
        (2..=4).contains(&count)
    }

    fn platform() -> Result<(&'static str, &'static str), String> {
        let os = match std::env::consts::OS {
            "macos" => "osx",
            "windows" => "windows",
            "linux" => "linux",
            "freebsd" => "freebsd",
            o => return Err(format!("no rclone build for {o}")),
        };
        let arch = match std::env::consts::ARCH {
            "x86_64" => "amd64",
            "aarch64" => "arm64",
            "x86" => "386",
            "arm" => "arm-v7",
            a => return Err(format!("no rclone build for {a}")),
        };
        Ok((os, arch))
    }

    pub fn install(ctx: eframe::egui::Context) -> Arc<Task> {
        let task = Arc::new(Task::default());
        let t = task.clone();
        std::thread::spawn(move || {
            let r = install_blocking(&t, &ctx);
            if r.is_ok() {
                rescan();
            }
            t.finish(r, &ctx);
        });
        task
    }

    fn agent() -> ureq::Agent {
        ureq::Agent::config_builder()
            .https_only(true)
            .timeout_connect(Some(std::time::Duration::from_secs(15)))
            .timeout_recv_response(Some(std::time::Duration::from_secs(30)))
            .timeout_global(Some(std::time::Duration::from_secs(600)))
            .user_agent(concat!("SquirrelDisk/", env!("CARGO_PKG_VERSION")))
            .build()
            .into()
    }

    fn install_blocking(t: &Task, ctx: &eframe::egui::Context) -> Result<(), String> {
        let (os, arch) = platform()?;
        let ag = agent();
        let get_text = |url: &str| -> Result<String, String> {
            ag.get(url).call().map_err(|e| format!("{url}: {e}"))?.body_mut().read_to_string().map_err(|e| e.to_string())
        };
        // "rclone v1.71.1"
        let version = get_text(&format!("{DL}/version.txt"))?;
        let version = version.trim().trim_start_matches("rclone").trim().to_string();
        if !valid_rclone_version(&version) {
            return Err(format!("unexpected rclone version '{version}'"));
        }
        let stem = format!("rclone-{version}-{os}-{arch}");
        let sums = get_text(&format!("{DL}/{version}/SHA256SUMS"))?;
        let want = sums
            .lines()
            .find_map(|l| {
                let mut it = l.split_whitespace();
                let (h, f) = (it.next()?, it.next()?);
                (f == format!("{stem}.zip")).then(|| h.to_lowercase())
            })
            .ok_or("checksum not found")?;

        let mut resp = ag.get(&format!("{DL}/{version}/{stem}.zip")).call().map_err(|e| e.to_string())?;
        let total = resp.headers().get("content-length").and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok()).unwrap_or(0u64);
        if total > MAX_RCLONE_ZIP_BYTES {
            return Err("rclone archive is too large".into());
        }
        t.total.store(total, Ordering::Relaxed);
        let mut body = resp.body_mut().with_config().limit(MAX_RCLONE_ZIP_BYTES).reader();
        let mut zip = Vec::with_capacity(total.min(64 * 1024 * 1024) as usize);
        let mut buf = vec![0u8; 64 * 1024];
        let mut last = std::time::Instant::now();
        loop {
            if t.cancel.load(Ordering::Acquire) {
                return Err("cancelled".into());
            }
            let n = body.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            if (zip.len() as u64).saturating_add(n as u64) > MAX_RCLONE_ZIP_BYTES {
                return Err("rclone archive exceeded size limit".into());
            }
            zip.extend_from_slice(&buf[..n]);
            t.got.store(zip.len() as u64, Ordering::Relaxed);
            if last.elapsed().as_millis() > 50 {
                ctx.request_repaint();
                last = std::time::Instant::now();
            }
        }
        let got = ring::digest::digest(&ring::digest::SHA256, &zip);
        let hex: String = got.as_ref().iter().map(|b| format!("{b:02x}")).collect();
        if hex != want {
            return Err("download corrupted (checksum mismatch)".into());
        }
        let exe = unzip_one(&zip, &format!("{stem}/{}", exe_name()))?;
        let dir = managed_dir().ok_or("no data folder")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(|e| e.to_string())?;
        }
        #[cfg(not(unix))]
        {
            std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        }
        let mut rand_bytes = [0u8; 8];
        ring::rand::SecureRandom::fill(&ring::rand::SystemRandom::new(), &mut rand_bytes).map_err(|_| "random generator failed".to_string())?;
        let suffix: String = rand_bytes.iter().map(|b| format!("{b:02x}")).collect();
        let tmp = dir.join(format!("{}.{suffix}.part", exe_name()));
        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o700);
        }
        let write_res = (|| -> Result<(), String> {
            let mut f = opts.open(&tmp).map_err(|e| e.to_string())?;
            f.write_all(&exe).map_err(|e| e.to_string())?;
            f.sync_all().map_err(|e| e.to_string())?;
            drop(f);
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
            }
            std::fs::rename(&tmp, dir.join(exe_name())).map_err(|e| e.to_string())
        })();
        if write_res.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        write_res
    }

    /// Extracts a single entry from a zip archive held in memory.
    pub(crate) fn unzip_one(zip: &[u8], name: &str) -> Result<Vec<u8>, String> {
        let u16at = |o: usize| -> Option<usize> { zip.get(o..o.checked_add(2)?).map(|b| u16::from_le_bytes([b[0], b[1]]) as usize) };
        let u32at = |o: usize| -> Option<usize> { zip.get(o..o.checked_add(4)?).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]) as usize) };
        let bad = || "bad zip archive".to_string();
        // end of central directory: last 22..(22+64k) bytes
        let lo = zip.len().saturating_sub(22 + 65535);
        let eocd = (lo..zip.len().saturating_sub(21)).rev().find(|&i| u32at(i) == Some(0x0605_4b50)).ok_or_else(bad)?;
        let entries = u16at(eocd.checked_add(10).ok_or_else(bad)?).ok_or_else(bad)?;
        let mut p = u32at(eocd.checked_add(16).ok_or_else(bad)?).ok_or_else(bad)?;
        for _ in 0..entries {
            if u32at(p) != Some(0x0201_4b50) {
                return Err(bad());
            }
            let method = u16at(p.checked_add(10).ok_or_else(bad)?).ok_or_else(bad)?;
            let csize = u32at(p.checked_add(20).ok_or_else(bad)?).ok_or_else(bad)?;
            let usize_ = u32at(p.checked_add(24).ok_or_else(bad)?).ok_or_else(bad)?;
            if usize_ > MAX_UNZIP_BYTES {
                return Err("archive entry is too large".into());
            }
            let n = u16at(p.checked_add(28).ok_or_else(bad)?).ok_or_else(bad)?;
            let e = u16at(p.checked_add(30).ok_or_else(bad)?).ok_or_else(bad)?;
            let c = u16at(p.checked_add(32).ok_or_else(bad)?).ok_or_else(bad)?;
            let local = u32at(p.checked_add(42).ok_or_else(bad)?).ok_or_else(bad)?;
            let name_start = p.checked_add(46).ok_or_else(bad)?;
            let name_end = name_start.checked_add(n).ok_or_else(bad)?;
            let ename = zip.get(name_start..name_end).ok_or_else(bad)?;
            if ename == name.as_bytes() {
                if u32at(local) != Some(0x0403_4b50) {
                    return Err(bad());
                }
                let l_n = u16at(local.checked_add(26).ok_or_else(bad)?).ok_or_else(bad)?;
                let l_e = u16at(local.checked_add(28).ok_or_else(bad)?).ok_or_else(bad)?;
                let start = local.checked_add(30).and_then(|v| v.checked_add(l_n)).and_then(|v| v.checked_add(l_e)).ok_or_else(bad)?;
                let end = start.checked_add(csize).ok_or_else(bad)?;
                let data = zip.get(start..end).ok_or_else(bad)?;
                let out = match method {
                    0 => data.to_vec(),
                    8 => {
                        let limit = usize_.saturating_add(1024).min(MAX_UNZIP_BYTES + 1024);
                        miniz_oxide::inflate::decompress_to_vec_with_limit(data, limit).map_err(|_| bad())?
                    }
                    _ => return Err("unsupported zip compression".into()),
                };
                if out.len() != usize_ {
                    return Err(bad());
                }
                return Ok(out);
            }
            p = name_end.checked_add(e).and_then(|v| v.checked_add(c)).ok_or_else(bad)?;
        }
        Err(format!("{name} not found in archive"))
    }
}

#[cfg(all(test, feature = "gui"))]
mod tests {
    /// Downloads the real rclone build: `cargo test -- --ignored rclone_install`
    #[test]
    fn rclone_errors_are_readable() {
        let s3 = "2026/09/28 12:14:28 ERROR : error listing: operation error S3: ListBuckets, https response error StatusCode: 403, RequestID: 2, api error InvalidAccessKeyId: The AWS Access Key Id you provided does not exist in our records.\n2026/09/28 12:14:28 NOTICE: Failed to lsd with 2 errors: last error was: operation error S3: ListBuckets, StatusCode: 403, api error InvalidAccessKeyId: The AWS Access Key Id you provided does not exist in our records.";
        assert_eq!(super::last_error(s3, ""), "InvalidAccessKeyId: The AWS Access Key Id you provided does not exist in our records.");
        let sftp = "2026/09/28 12:14:28 NOTICE: t1: No host key validation is being performed.\n2026/09/28 12:14:28 CRITICAL: Failed to create file system for \"t1:\": NewFs: couldn't connect SSH: dial tcp: lookup example.invalid: no such host";
        assert_eq!(super::last_error(sftp, ""), "create file system for \"t1:\": NewFs: couldn't connect SSH: dial tcp: lookup example.invalid: no such host");
    }

    #[test]
    fn rclone_version_and_zip_validation() {
        assert!(super::valid_rclone_version("v1.71.1"));
        assert!(super::valid_rclone_version("v1.71"));
        assert!(super::valid_rclone_version("v1.71.1.2"));
        assert!(!super::valid_rclone_version("v1/../../evil"));
        assert!(!super::valid_rclone_version("v1.0?foo=bar"));
        assert!(!super::valid_rclone_version("1.71.1"));
        assert!(!super::valid_rclone_version("v"));
        assert!(!super::valid_rclone_version("v1..2"));
        assert!(!super::valid_rclone_version("v1.2.3.4.5"));
        assert!(!super::valid_rclone_version("v1.71."));
        assert!(super::unzip_one(&[], "rclone").is_err());
        assert!(super::unzip_one(b"PK\x05\x06\x00\x00\x00\x00\x01\x00\x01\x00\xff\xff\xff\xff\xff\xff\xff\xff\x00\x00", "rclone").is_err());
    }

    #[test]
    #[ignore]
    fn rclone_install() {
        let dir = std::env::temp_dir().join("sqd-rclone-test");
        std::env::set_var("SQD_RCLONE_HOME", &dir);
        let t = super::install(eframe::egui::Context::default());
        while t.finished().is_none() {
            std::thread::sleep(std::time::Duration::from_millis(200));
        }
        assert_eq!(t.finished(), Some(Ok(())));
        assert!(dir.join(super::exe_name()).is_file());
    }
}

#[cfg(test)]
mod portable_tests {
    use std::path::PathBuf;

    fn rclone_config(c: &std::process::Command) -> Option<PathBuf> {
        c.get_envs().find(|(k, _)| *k == "RCLONE_CONFIG").and_then(|(_, v)| v).map(PathBuf::from)
    }

    /// One test, since both cases change process-wide state.
    #[test]
    fn portable_config_dir() {
        let exe_dir = std::env::current_exe().unwrap().parent().unwrap().to_path_buf();
        let portable = exe_dir.join("portable");
        std::fs::create_dir_all(&portable).unwrap();
        assert_eq!(crate::settings::config_dir(), Some(portable.clone()));
        assert_eq!(super::managed_dir(), Some(portable.join("bin")));
        assert_eq!(rclone_config(&super::command()), Some(portable.join("rclone.conf")));

        let custom = std::env::temp_dir().join("sqd-portable-test");
        std::env::set_var("SQUIRRELDISK_CONFIG_DIR", &custom);
        assert_eq!(crate::settings::config_dir(), Some(custom.clone()));
        assert_eq!(rclone_config(&super::command()), Some(custom.join("rclone.conf")));
        std::env::remove_var("SQUIRRELDISK_CONFIG_DIR");

        std::fs::remove_dir(&portable).unwrap();
        assert_ne!(crate::settings::config_dir(), Some(portable));
        assert_eq!(rclone_config(&super::command()), None);
    }

    #[test]
    fn remote_path_validation() {
        assert!(super::valid_remote_path("gdrive:folder/file.txt"));
        assert!(super::valid_remote_path("s3:my-bucket/backups"));
        assert!(!super::valid_remote_path(""));
        assert!(!super::valid_remote_path("-x"));
        assert!(!super::valid_remote_path("--config=/tmp/evil.conf"));
        assert!(!super::valid_remote_path("gdrive:a\nb"));
    }
}
