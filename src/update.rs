//! Self-update from GitHub releases.
//!
//! Release assets are expected to be named `squirreldisk-<target-triple>` (plus
//! `.exe` on Windows), as produced by `.github/workflows/release.yml`.
//!
//! On macOS the app inside `SquirrelDisk.app` installs [`MAC_APP_ASSET`]
//! only: the whole signed and notarized bundle, verified against
//! [`MAC_TEAM_ID`] and [`MAC_BUNDLE_ID`]. It never falls back to a raw
//! executable, so a bundle verification failure cannot be bypassed (raw
//! binaries remain published for updaters before 2.7.0).

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub use crate::GITHUB_REPO;

/// The zipped, signed and notarized `SquirrelDisk.app` of a release.
pub const MAC_APP_ASSET: &str = "SquirrelDisk-macOS-app.zip";
/// The Apple Developer ID team that signs SquirrelDisk: a downloaded app signed
/// by anyone else is never installed.
#[cfg(target_os = "macos")]
pub const MAC_TEAM_ID: &str = "36V573BD55";
/// The bundle identifier, also the signing identifier of the raw macOS binaries.
#[cfg(target_os = "macos")]
pub const MAC_BUNDLE_ID: &str = "com.squirreldisk.app";

/// Minimum plausible size for an update download (1 MB).
const MIN_DOWNLOAD_BYTES: u64 = 1_000_000;
/// Maximum size allowed for an update download (256 MiB).
const MAX_DOWNLOAD_BYTES: u64 = 256 << 20;

/// Returns whether `url` is a safe HTTPS GitHub release download URL for this repository.
/// Note: GitHub redirects release downloads to its CDN (`objects.githubusercontent.com`);
/// `http_agent` enforces `https_only(true)` across redirects.
pub fn valid_release_url(url: &str) -> bool {
    let prefix = format!("https://github.com/{GITHUB_REPO}/releases/download/");
    let Some(rest) = url.strip_prefix(&prefix) else { return false };
    let Some((tag, asset)) = rest.rsplit_once('/') else { return false };
    !tag.is_empty()
        && !asset.is_empty()
        && !url.contains("..")
        && !url.to_ascii_lowercase().contains("%2e")
        && !url.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '\\' | '"' | '<' | '>'))
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .timeout_connect(Some(std::time::Duration::from_secs(15)))
        .timeout_recv_response(Some(std::time::Duration::from_secs(30)))
        .timeout_global(Some(std::time::Duration::from_secs(600)))
        .user_agent(concat!("SquirrelDisk/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

fn random_hex() -> Result<String, String> {
    use ring::rand::{SecureRandom, SystemRandom};
    use std::fmt::Write;
    let mut bytes = [0u8; 8];
    SystemRandom::new().fill(&mut bytes).map_err(|_| "random generator failed".to_string())?;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    Ok(s)
}

/// Creates a new uniquely named directory inside `temp_dir()` without following
/// symlinks or reusing an existing directory (owner-only `0o700` on Unix; on
/// Windows it relies on the user's temp directory ACL).
fn create_private_dir(prefix: &str) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(format!("{prefix}-{}-{}", std::process::id(), random_hex()?));
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| e.to_string())?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir(&dir).map_err(|e| e.to_string())?;
    }
    Ok(dir)
}

pub fn current_target() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "aarch64-apple-darwin"
    } else if cfg!(target_os = "macos") {
        "x86_64-apple-darwin"
    } else if cfg!(all(windows, target_arch = "aarch64")) {
        "aarch64-pc-windows-msvc"
    } else if cfg!(windows) {
        "x86_64-pc-windows-msvc"
    } else if cfg!(target_arch = "aarch64") {
        "aarch64-unknown-linux-gnu"
    } else {
        "x86_64-unknown-linux-gnu"
    }
}

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    /// The release's description on GitHub, as Markdown.
    pub notes: String,
    /// The executable for this platform (the AppImage when running from one).
    pub asset_url: Option<String>,
    /// Expected lowercase SHA-256 hex digest for `asset_url`.
    pub asset_sha256: Option<String>,
    /// macOS, running from `SquirrelDisk.app`: the zipped signed bundle.
    pub app_url: Option<String>,
    /// Expected lowercase SHA-256 hex digest for `app_url`.
    pub app_sha256: Option<String>,
}

impl Release {
    /// Whether this release has a checksum-verified build this copy of the app can install.
    pub fn installable(&self) -> bool {
        if running_bundle().is_some() {
            self.app_url.is_some() && self.app_sha256.is_some()
        } else {
            self.asset_url.is_some() && self.asset_sha256.is_some()
        }
    }
}

#[derive(Clone, Debug)]
pub enum State {
    Idle,
    Checking,
    UpToDate,
    Available(Release),
    Downloading,
    Ready(String),
    Failed(String),
}

pub struct Updater {
    pub state: Arc<Mutex<State>>,
    pub downloaded: Arc<AtomicU64>,
    pub total: Arc<AtomicU64>,
    /// The newer release last found, kept while it downloads and installs.
    pub latest: Arc<Mutex<Option<Release>>>,
}

/// A line of release notes, ready to show.
#[derive(Debug, PartialEq)]
pub enum Note {
    Heading(String),
    /// A list item: its opening words in bold, if any, and the rest.
    Bullet(String, String),
    Text(String),
}

/// Release notes as plain lines: what is new, without the Markdown marks and
/// without the sections on how to download and first open the app.
pub fn notes(markdown: &str) -> Vec<Note> {
    // `[text](url)` becomes text; emphasis and code marks go
    fn plain(s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(open) = rest.find('[') {
            let link = rest[open..].find("](").and_then(|mid| rest[open + mid..].find(')').map(|end| (open + mid, open + mid + end)));
            match link {
                Some((mid, end)) => {
                    out.push_str(&rest[..open]);
                    out.push_str(&rest[open + 1..mid]);
                    rest = &rest[end + 1..];
                }
                None => break,
            }
        }
        out.push_str(rest);
        // (the bundled fonts have no arrow)
        out.replace("**", "").replace("__", "").replace('`', "").replace('→', ">").trim().to_string()
    }
    let mut lines = Vec::new();
    for line in markdown.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with("```") || line.starts_with("![") || line.starts_with("<!--") {
            continue;
        }
        if let Some(h) = line.strip_prefix('#') {
            let h = plain(h.trim_start_matches('#'));
            if matches!(h.to_lowercase().as_str(), "downloads" | "download" | "first launch" | "install" | "installation") {
                break;
            }
            lines.push(Note::Heading(h));
        } else if let Some(item) = ["- ", "* ", "+ "].iter().find_map(|m| line.strip_prefix(m)) {
            let lead = item.strip_prefix("**").and_then(|r| r.split_once("**"));
            lines.push(match lead {
                Some((lead, rest)) => Note::Bullet(plain(lead), plain(rest)),
                None => Note::Bullet(String::new(), plain(item)),
            });
        } else if !line.to_lowercase().contains("full changelog") {
            lines.push(Note::Text(plain(line)));
        }
    }
    lines
}

#[derive(serde::Deserialize)]
struct GhRelease {
    tag_name: String,
    #[serde(default)]
    body: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    assets: Vec<GhAsset>,
}

#[derive(serde::Deserialize)]
struct GhAsset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    digest: Option<String>,
}

/// Parses a SHA-256 digest from GitHub's `sha256:<64 hex>` format or a raw
/// 64-character hex string (e.g. from a `.sha256` sidecar file).
pub fn parse_sha256_digest(s: &str) -> Option<String> {
    let token = s.trim_start_matches('\u{feff}').split_whitespace().next()?.trim();
    let hex = token.strip_prefix("sha256:").or_else(|| token.strip_prefix("SHA256:")).unwrap_or(token);
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(hex.to_ascii_lowercase())
}

fn hex_to_sha256(hex: &str) -> Option<[u8; 32]> {
    if hex.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = u8::from_str_radix(hex.get(i * 2..i * 2 + 2)?, 16).ok()?;
    }
    Some(out)
}

fn resolve_asset_sha256(asset: &GhAsset, assets: &[GhAsset]) -> Option<String> {
    if let Some(d) = asset.digest.as_deref().and_then(parse_sha256_digest) {
        return Some(d);
    }
    let sidecar_name = format!("{}.sha256", asset.name);
    let sidecar = assets.iter().find(|a| a.name == sidecar_name)?;
    if !valid_release_url(&sidecar.browser_download_url) {
        crate::launchlog::line(&format!("update: rejected untrusted checksum URL: {}", sidecar.browser_download_url));
        return None;
    }
    let mut resp = http_agent().get(&sidecar.browser_download_url).call().ok()?;
    let text = resp.body_mut().with_config().limit(4096).read_to_string().ok()?;
    parse_sha256_digest(&text)
}

/// When running from an AppImage, the path of the .AppImage file (set by the
/// AppImage runtime). The executable itself lives on a read-only mount, so
/// updates replace this file instead.
pub fn appimage_path() -> Option<std::path::PathBuf> {
    std::env::var_os("APPIMAGE").map(std::path::PathBuf::from).filter(|p| p.is_file())
}

fn appimage_asset() -> &'static str {
    if cfg!(target_arch = "aarch64") {
        "SquirrelDisk-aarch64.AppImage"
    } else {
        "SquirrelDisk-x86_64.AppImage"
    }
}

/// Compares dotted versions numerically ("2.10.0" > "2.9.3").
pub fn is_newer(candidate: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> {
        s.trim_start_matches('v').split(['.', '-']).map(|p| p.parse().unwrap_or(0)).collect()
    };
    let (a, b) = (parse(candidate), parse(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

impl Updater {
    pub fn new() -> Self {
        Updater {
            state: Arc::new(Mutex::new(State::Idle)),
            downloaded: Arc::new(AtomicU64::new(0)),
            total: Arc::new(AtomicU64::new(0)),
            latest: Arc::new(Mutex::new(None)),
        }
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    pub fn check(&self, ctx: eframe::egui::Context) {
        let (st, latest) = (self.state.clone(), self.latest.clone());
        *st.lock().unwrap() = State::Checking;
        std::thread::spawn(move || {
            let r = (|| -> Result<State, String> {
                let url = format!("https://api.github.com/repos/{GITHUB_REPO}/releases/latest");
                let mut resp = http_agent()
                    .get(&url)
                    .header("Accept", "application/vnd.github+json")
                    .call()
                    .map_err(|e| e.to_string())?;
                let rel: GhRelease = resp.body_mut().read_json().map_err(|e| e.to_string())?;
                if rel.draft || rel.prerelease || !is_newer(&rel.tag_name, env!("CARGO_PKG_VERSION")) {
                    return Ok(State::UpToDate);
                }
                let want = format!("squirreldisk-{}", current_target());
                let check_url = |u: &str| {
                    let ok = valid_release_url(u);
                    if !ok {
                        crate::launchlog::line(&format!("update: rejected untrusted asset URL: {u}"));
                    }
                    ok
                };
                let resolve = |a: Option<&GhAsset>| -> (Option<String>, Option<String>) {
                    let Some(a) = a else { return (None, None) };
                    if !check_url(&a.browser_download_url) {
                        return (None, None);
                    }
                    let Some(sha256) = resolve_asset_sha256(a, &rel.assets) else {
                        crate::launchlog::line(&format!("update: missing or invalid SHA-256 checksum for {}", a.name));
                        return (None, None);
                    };
                    (Some(a.browser_download_url.clone()), Some(sha256))
                };
                let (asset, asset_sha256) = resolve(rel.assets.iter().find(|a| {
                    if appimage_path().is_some() {
                        a.name == appimage_asset()
                    } else {
                        a.name == want || a.name == format!("{want}.exe")
                    }
                }));
                let (app, app_sha256) = resolve(running_bundle().and_then(|_| rel.assets.iter().find(|a| a.name == MAC_APP_ASSET)));
                let release = Release {
                    version: rel.tag_name.trim_start_matches('v').to_string(),
                    notes: rel.body,
                    asset_url: asset,
                    asset_sha256,
                    app_url: app,
                    app_sha256,
                };
                if !release.installable() {
                    return Err("release has no checksum-verified build for this platform".into());
                }
                Ok(State::Available(release))
            })();
            if let Ok(State::Available(release)) = &r {
                *latest.lock().unwrap() = Some(release.clone());
            }
            *st.lock().unwrap() = r.unwrap_or_else(State::Failed);
            ctx.request_repaint();
        });
    }

    pub fn install(&self, rel: Release, ctx: eframe::egui::Context) {
        if !rel.installable() {
            *self.state.lock().unwrap() = State::Failed("no build for this platform in the release".into());
            return;
        }
        let (st, dl, total) = (self.state.clone(), self.downloaded.clone(), self.total.clone());
        dl.store(0, Ordering::Relaxed);
        total.store(0, Ordering::Relaxed);
        *st.lock().unwrap() = State::Downloading;
        std::thread::spawn(move || {
            let r = if let Some(bundle) = running_bundle() {
                match (&rel.app_url, &rel.app_sha256) {
                    (Some(url), Some(sha256)) => install_bundle(url, sha256, &bundle, &rel.version, &dl, &total, &ctx),
                    _ => Err("release has no checksum-verified signed macOS app bundle".to_string()),
                }
            } else {
                match (&rel.asset_url, &rel.asset_sha256) {
                    (Some(url), Some(sha256)) => install_executable(url, sha256, &dl, &total, &ctx),
                    _ => Err("release has no checksum-verified build for this platform".to_string()),
                }
            };
            *st.lock().unwrap() = match r {
                Ok(()) => State::Ready(rel.version.clone()),
                Err(e) => State::Failed(e),
            };
            ctx.request_repaint();
        });
    }
}

/// Downloads `url` to a new file at `dest` (fails if `dest` already exists),
/// verifies its SHA-256 digest against `expected_sha256`, and counts progress
/// in `dl` and `total`.
fn download(url: &str, expected_sha256: &str, dest: &Path, dl: &AtomicU64, total: &AtomicU64, ctx: &eframe::egui::Context) -> Result<(), String> {
    if !valid_release_url(url) {
        return Err("untrusted download URL".into());
    }
    let expected = parse_sha256_digest(expected_sha256)
        .and_then(|h| hex_to_sha256(&h))
        .ok_or_else(|| "invalid expected SHA-256 checksum".to_string())?;
    let resp = http_agent().get(url).call().map_err(|e| e.to_string())?;
    let content_len = resp.body().content_length().unwrap_or(0);
    if content_len > MAX_DOWNLOAD_BYTES {
        return Err("the update is too large to download".into());
    }
    total.store(content_len, Ordering::Relaxed);
    let mut reader = resp.into_body().into_reader();
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o700);
    }
    let mut f = opts.open(dest).map_err(|e| e.to_string())?;
    let mut hasher = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = vec![0u8; 64 * 1024];
    let mut written = 0u64;
    let res = (|| -> Result<(), String> {
        loop {
            let n = reader.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            written = written.saturating_add(n as u64);
            if written > MAX_DOWNLOAD_BYTES {
                return Err("the update exceeded the download size limit".into());
            }
            hasher.update(&buf[..n]);
            std::io::Write::write_all(&mut f, &buf[..n]).map_err(|e| e.to_string())?;
            dl.fetch_add(n as u64, Ordering::Relaxed);
            ctx.request_repaint();
        }
        f.sync_all().map_err(|e| e.to_string())?;
        drop(f);
        if written < MIN_DOWNLOAD_BYTES {
            return Err("downloaded file looks broken".into());
        }
        let actual = hasher.finish();
        ring::constant_time::verify_slices_are_equal(actual.as_ref(), &expected)
            .map_err(|_| "downloaded update failed SHA-256 verification".to_string())?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    res
}

/// Replaces the running executable (or the AppImage) with the verified file at `url`.
fn install_executable(url: &str, expected_sha256: &str, dl: &AtomicU64, total: &AtomicU64, ctx: &eframe::egui::Context) -> Result<(), String> {
    let appimage = appimage_path();
    if let Some(target) = &appimage {
        // Download next to the AppImage so the final rename is atomic.
        let tmp = target.with_file_name(format!(".squirreldisk-update-{}-{}.AppImage", std::process::id(), random_hex()?));
        if let Err(e) = download(url, expected_sha256, &tmp, dl, total, ctx) {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
        }
        if let Err(e) = std::fs::rename(&tmp, target) {
            let _ = std::fs::remove_file(&tmp);
            return Err(format!("can't replace {}: {e}", target.display()));
        }
        return Ok(());
    }
    let work = create_private_dir("squirreldisk-update")?;
    let r = (|| {
        let tmp = work.join("squirreldisk");
        download(url, expected_sha256, &tmp, dl, total, ctx)?;
        #[cfg(target_os = "macos")]
        check_binary(&tmp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755));
        }
        self_replace::self_replace(&tmp).map_err(|e| e.to_string())
    })();
    let _ = std::fs::remove_dir_all(&work);
    r
}

/// The `SquirrelDisk.app` this executable runs from, if any (macOS).
/// Cached for the process lifetime because `Release::installable` checks it from the UI thread.
pub fn running_bundle() -> Option<PathBuf> {
    static BUNDLE: std::sync::OnceLock<Option<PathBuf>> = std::sync::OnceLock::new();
    BUNDLE
        .get_or_init(|| {
            if !cfg!(target_os = "macos") {
                return None;
            }
            let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
            let contents = exe.parent().filter(|p| p.ends_with("MacOS"))?.parent().filter(|p| p.ends_with("Contents"))?;
            contents.parent().filter(|p| p.extension().is_some_and(|e| e == "app")).map(Path::to_path_buf)
        })
        .clone()
}

/// Downloads the zipped app at `url`, checks it is SquirrelDisk `version`
/// signed by [`MAC_TEAM_ID`], and swaps it into `bundle`. On any error the
/// installed app is left as it was.
#[cfg(target_os = "macos")]
fn install_bundle(url: &str, expected_sha256: &str, bundle: &Path, version: &str, dl: &AtomicU64, total: &AtomicU64, ctx: &eframe::egui::Context) -> Result<(), String> {
    let work = create_private_dir("squirreldisk-update")?;
    let r = (|| {
        let zip = work.join("app.zip");
        download(url, expected_sha256, &zip, dl, total, ctx)?;
        let unpacked = work.join("unpacked");
        run("/usr/bin/ditto", &["-x".as_ref(), "-k".as_ref(), zip.as_os_str(), unpacked.as_os_str()])?;
        let new_app = unpacked.join("SquirrelDisk.app");
        check_app(&new_app, version)?;
        swap_contents(bundle, &new_app.join("Contents"))
    })();
    let _ = std::fs::remove_dir_all(&work);
    r
}

#[cfg(not(target_os = "macos"))]
fn install_bundle(_: &str, _: &str, _: &Path, _: &str, _: &AtomicU64, _: &AtomicU64, _: &eframe::egui::Context) -> Result<(), String> {
    Err("not on macOS".into())
}

/// Runs a system tool, returning its standard error output.
#[cfg(target_os = "macos")]
fn run(tool: &str, args: &[&std::ffi::OsStr]) -> Result<String, String> {
    let out = std::process::Command::new(tool).args(args).output().map_err(|e| format!("{tool}: {e}"))?;
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    if out.status.success() {
        Ok(err)
    } else {
        Err(format!("{tool}: {}", err.trim()))
    }
}

/// Verifies that a macOS bundle or binary has a valid code signature from
/// [`MAC_TEAM_ID`] with identifier [`MAC_BUNDLE_ID`].
#[cfg(target_os = "macos")]
fn verify_signed(path: &Path, deep: bool, what: &str) -> Result<(), String> {
    let mut args: Vec<&std::ffi::OsStr> = vec!["--verify".as_ref()];
    if deep {
        args.push("--deep".as_ref());
    }
    args.push("--strict".as_ref());
    args.push(path.as_os_str());
    run("/usr/bin/codesign", &args)?;
    let info = run("/usr/bin/codesign", &["-dv".as_ref(), path.as_os_str()])?;
    let team = format!("TeamIdentifier={MAC_TEAM_ID}");
    let id = format!("Identifier={MAC_BUNDLE_ID}");
    if !info.lines().any(|l| l == team) || !info.lines().any(|l| l == id) {
        return Err(format!("the downloaded {what} isn't signed by SquirrelDisk"));
    }
    Ok(())
}

/// Checks that a bare macOS executable is validly signed by [`MAC_TEAM_ID`].
#[cfg(target_os = "macos")]
fn check_binary(bin: &Path) -> Result<(), String> {
    verify_signed(bin, false, "binary")
}

/// Checks that `app` is a complete SquirrelDisk `version`, validly signed by
/// [`MAC_TEAM_ID`].
#[cfg(target_os = "macos")]
fn check_app(app: &Path, version: &str) -> Result<(), String> {
    if !app.join("Contents/MacOS/SquirrelDisk").is_file() {
        return Err("the downloaded app is incomplete".into());
    }
    verify_signed(app, true, "app")?;
    let plist = app.join("Contents/Info.plist");
    let out = std::process::Command::new("/usr/bin/plutil")
        .args(["-extract", "CFBundleShortVersionString", "raw"])
        .arg(&plist)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("plutil failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let found = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if found != version {
        return Err(format!("the downloaded app is version {found}, not {version}"));
    }
    Ok(())
}

/// Puts `new_contents` in place of `bundle/Contents`, in one atomic step when
/// the file system allows it. Only the bundle's own folder needs to be
/// writable, as for replacing the executable.
#[cfg(target_os = "macos")]
fn swap_contents(bundle: &Path, new_contents: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let contents = bundle.join("Contents");
    // leftovers of an update that was interrupted
    if let Ok(entries) = std::fs::read_dir(bundle) {
        for e in entries.flatten() {
            if e.file_name().as_bytes().starts_with(b".Contents-") {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
    }
    let staged = bundle.join(format!(".Contents-new-{}", std::process::id()));
    if std::fs::rename(new_contents, &staged).is_err() {
        // another volume: copy it next to the old one first
        if let Err(e) = run("/usr/bin/ditto", &[new_contents.as_os_str(), staged.as_os_str()]) {
            let _ = std::fs::remove_dir_all(&staged);
            return Err(e);
        }
    }
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|e| e.to_string());
    let (from, to) = (c(&staged)?, c(&contents)?);
    // SAFETY: both are valid NUL-terminated paths.
    if unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_SWAP) } == 0 {
        // `staged` now holds the old contents
        let _ = std::fs::remove_dir_all(&staged);
        return Ok(());
    }
    // no atomic swap on this file system: two renames, undone on failure
    let old = bundle.join(format!(".Contents-old-{}", std::process::id()));
    if let Err(e) = std::fs::rename(&contents, &old) {
        let _ = std::fs::remove_dir_all(&staged);
        return Err(format!("can't replace {}: {e}", contents.display()));
    }
    if let Err(e) = std::fs::rename(&staged, &contents) {
        let _ = std::fs::rename(&old, &contents);
        let _ = std::fs::remove_dir_all(&staged);
        return Err(format!("can't replace {}: {e}", contents.display()));
    }
    let _ = std::fs::remove_dir_all(&old);
    Ok(())
}

/// Relaunches the (updated) executable and exits.
pub fn restart() {
    if let Some(appimage) = appimage_path() {
        let _ = std::process::Command::new(appimage).spawn();
        std::process::exit(0);
    }
    if let Ok(exe) = std::env::current_exe() {
        // Inside a macOS bundle, relaunch the .app so it keeps its Dock identity.
        let bundle = exe.ancestors().find(|p| p.extension().is_some_and(|e| e == "app")).map(|p| p.to_path_buf());
        match bundle {
            Some(app) if cfg!(target_os = "macos") => {
                let _ = std::process::Command::new("open").arg("-n").arg(app).spawn();
            }
            _ => {
                let _ = std::process::Command::new(exe).spawn();
            }
        }
    }
    std::process::exit(0);
}

#[cfg(test)]
mod tests {
    #[test]
    fn release_notes_become_plain_lines() {
        use super::{notes, Note};
        let md = "## App 2.6\n\n- **Faster scans.** Now with `--fresh`, see [the docs](https://x.y/z) → here.\n* plain item\n\nA [link](https://a.b) and **bold**.\n**Full Changelog**: https://github.com/a/b/compare/1...2\n\n### Downloads\n- **macOS:** the dmg\n";
        assert_eq!(
            notes(md),
            [
                Note::Heading("App 2.6".into()),
                Note::Bullet("Faster scans.".into(), "Now with --fresh, see the docs > here.".into()),
                Note::Bullet(String::new(), "plain item".into()),
                Note::Text("A link and bold.".into()),
            ]
        );
        assert!(notes("").is_empty());
    }

    #[test]
    fn versions() {
        assert!(super::is_newer("v2.1.0", "2.0.9"));
        assert!(super::is_newer("2.10.0", "2.9.0"));
        assert!(!super::is_newer("2.0.0", "2.0.0"));
        assert!(!super::is_newer("1.9", "2.0.0"));
    }

    #[test]
    fn release_url_validation() {
        let base = format!("https://github.com/{}/releases/download/v2.7.1/", super::GITHUB_REPO);
        assert!(super::valid_release_url(&format!("{base}SquirrelDisk-macOS-app.zip")));
        assert!(!super::valid_release_url(&format!("http://github.com/{}/releases/download/v2.7.1/a.zip", super::GITHUB_REPO)));
        assert!(!super::valid_release_url("https://github.com/evil/repo/releases/download/v1.0/a.zip"));
        assert!(!super::valid_release_url("https://evil.example/SquirrelDisk.zip"));
        assert!(!super::valid_release_url(&format!("{base}../evil.zip")));
        assert!(!super::valid_release_url(&format!("{base}%2e%2e/evil.zip")));
        assert!(!super::valid_release_url(&format!("{base}%2E./evil.zip")));
        assert!(!super::valid_release_url(&format!("{base}bad\r\nfile.zip")));
        assert!(!super::valid_release_url(&format!("HTTPS://GITHUB.COM/{}/releases/download/v2.7.1/a.zip", super::GITHUB_REPO)));
        assert!(!super::valid_release_url(&format!("{base}bad file.zip")));
        assert!(!super::valid_release_url(&format!("{base}bad\"file.zip")));
        assert!(!super::valid_release_url(&base));
        assert!(!super::valid_release_url(&format!("https://github.com/{}/releases/download/", super::GITHUB_REPO)));
        assert!(!super::valid_release_url(&format!("https://github.com/{}/releases/download/v2.7.1", super::GITHUB_REPO)));
        assert!(!super::valid_release_url(&format!("https://github.com/{}/releases/download//a.zip", super::GITHUB_REPO)));
    }

    #[test]
    fn random_hex_is_unique_lowercase_hex() {
        let a = super::random_hex().unwrap();
        let b = super::random_hex().unwrap();
        assert_eq!(a.len(), 16);
        assert!(a.chars().all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_ne!(a, b);
    }

    #[test]
    fn private_dir_is_unique_and_restricted() {
        let a = super::create_private_dir("sqd-upd-test").unwrap();
        let b = super::create_private_dir("sqd-upd-test").unwrap();
        assert_ne!(a, b);
        assert!(a.is_dir() && b.is_dir());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&a).unwrap().permissions().mode() & 0o777, 0o700);
        }
        let _ = std::fs::remove_dir_all(&a);
        let _ = std::fs::remove_dir_all(&b);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn swapping_contents_keeps_the_bundle_whole() {
        let dir = std::env::temp_dir().join(format!("squirreldisk-swap-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let bundle = dir.join("SquirrelDisk.app");
        std::fs::create_dir_all(bundle.join("Contents/MacOS")).unwrap();
        std::fs::write(bundle.join("Contents/MacOS/SquirrelDisk"), "old").unwrap();
        std::fs::create_dir_all(bundle.join(".Contents-new-1")).unwrap(); // leftover of an interrupted update
        let new = dir.join("unpacked/SquirrelDisk.app/Contents");
        std::fs::create_dir_all(new.join("MacOS")).unwrap();
        std::fs::write(new.join("MacOS/SquirrelDisk"), "new").unwrap();
        super::swap_contents(&bundle, &new).unwrap();
        assert_eq!(std::fs::read_to_string(bundle.join("Contents/MacOS/SquirrelDisk")).unwrap(), "new");
        let names: Vec<_> = std::fs::read_dir(&bundle).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(names, ["Contents"]);
        assert!(!new.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn sha256_parsing_and_installable_check() {
        let upper = "A".repeat(64);
        let lower = "a".repeat(64);
        assert_eq!(super::parse_sha256_digest(&format!("sha256:{upper}")), Some(lower.clone()));
        assert_eq!(super::parse_sha256_digest(&format!("SHA256:{upper}")), Some(lower.clone()));
        assert_eq!(super::parse_sha256_digest(&format!("\u{feff}{upper}  squirreldisk.exe\n")), Some(lower.clone()));
        assert_eq!(super::parse_sha256_digest("   "), None);
        assert_eq!(super::parse_sha256_digest("sha512:abc"), None);
        assert_eq!(super::parse_sha256_digest("abc"), None);
        assert_eq!(super::parse_sha256_digest(&"g".repeat(64)), None);
        assert!(super::hex_to_sha256(&lower).is_some());
        assert!(super::hex_to_sha256("short").is_none());

        let r_no_hash = super::Release {
            version: "9.9.9".into(),
            notes: String::new(),
            asset_url: Some("https://example.com/a.exe".into()),
            asset_sha256: None,
            app_url: Some("https://example.com/a.zip".into()),
            app_sha256: None,
        };
        assert!(!r_no_hash.installable());
        let r_with_hash = super::Release {
            asset_sha256: Some(lower.clone()),
            app_sha256: Some(lower),
            ..r_no_hash
        };
        assert!(r_with_hash.installable());
    }

    /// End-to-end check against a real signed app, run by hand:
    /// SD_TEST_BUNDLE=<installed .app> SD_TEST_URL=<zip url> SD_TEST_SHA256=<hex> SD_TEST_VERSION=<x.y.z> cargo test -- --ignored install_signed_bundle
    #[cfg(target_os = "macos")]
    #[test]
    #[ignore]
    fn install_signed_bundle() {
        let var = |k| std::env::var(k).unwrap();
        let (dl, total) = (super::AtomicU64::new(0), super::AtomicU64::new(0));
        let r = super::install_bundle(&var("SD_TEST_URL"), &var("SD_TEST_SHA256"), std::path::Path::new(&var("SD_TEST_BUNDLE")), &var("SD_TEST_VERSION"), &dl, &total, &Default::default());
        r.unwrap();
    }
}
