//! **Everything SquirrelDisk ever sends about sponsors is in this file.**
//!
//! | When                        | Request                                   | Contains                          |
//! |-----------------------------|-------------------------------------------|-----------------------------------|
//! | at launch                   | `GET  /ads.json` (or `?v=<ver>` if stats on) | minimal UA, or version/OS/arch if stats on |
//! | every hour (only if stats on) | `GET  /ads.json?v=<app version>&ping=1` | app version, OS and CPU type      |
//! | after catalog load          | `GET /<picture>` (prefetched uniformly)   | same catalog images for all users |
//! | when you click the banner   | browser opens `GET /c/<ad id>?p=<place>` (or direct URL if stats off) | ad id + "home"/"panel" |
//! | at most once a day (if stats on) | `POST /impressions`                  | `{v, counts:[{ad, placement, n}]}`|
//!
//! When anonymous stats are on, requests carry `SquirrelDisk/<version> (<os>; <arch>)`;
//! when off, requests carry only `SquirrelDisk` and no hourly pings or impressions are sent.
//!
//! No user id, device id, cookie, timestamp, path, file name, interest or disk
//! information is ever included. Interests are only used locally to choose
//! among ads that were all downloaded anyway. Pictures are prefetched uniformly
//! across the catalog from this server only (HTTPS-only, redirects disabled),
//! kept as long as `Cache-Control: max-age` allows, and conditional tracking
//! headers (`If-None-Match`, `If-Modified-Since`) are never stored or sent.
//!
//! The server counts `/ads.json` requests without `ping` as launches, and
//! all of them to know how many copies are open. From the IP address it
//! derives the country and city and a monthly pseudonymous code to count daily
//! users; the address itself is not stored (see web/lib/analytics.ts).

use super::Ad;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

pub const API: &str = "https://www.squirreldisk.com";

#[cfg(target_os = "macos")]
macro_rules! os { () => { "macos" } }
#[cfg(target_os = "windows")]
macro_rules! os { () => { "windows" } }
#[cfg(not(any(target_os = "macos", target_os = "windows")))]
macro_rules! os { () => { "linux" } }

#[cfg(target_arch = "aarch64")]
macro_rules! arch { () => { "aarch64" } }
#[cfg(target_arch = "x86_64")]
macro_rules! arch { () => { "x86_64" } }
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
macro_rules! arch { () => { "other" } }

const UA: &str = concat!("SquirrelDisk/", env!("CARGO_PKG_VERSION"), " (", os!(), "; ", arch!(), ")");
const UA_MINIMAL: &str = "SquirrelDisk";

fn http_agent(ua: &str) -> ureq::Agent {
    ureq::Agent::config_builder()
        .https_only(true)
        .max_redirects(0)
        .timeout_connect(Some(std::time::Duration::from_secs(15)))
        .timeout_recv_response(Some(std::time::Duration::from_secs(30)))
        .timeout_global(Some(std::time::Duration::from_secs(60)))
        .user_agent(ua)
        .build()
        .into()
}

/// Validates that `url` is a clean `https://` URL with a non-empty host and no
/// control, whitespace, or shell/HTML-breaking characters.
pub fn valid_https_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    !host.is_empty()
        && !host.contains('@')
        && !url.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '\\' | '<' | '>'))
}

#[derive(serde::Deserialize)]
struct Catalog {
    #[serde(default)]
    ads: Vec<Ad>,
}

/// `GET /ads.json`: the same request for every user. When `measurement` is
/// false, no version/ping parameters or platform User-Agent are sent.
pub fn fetch_catalog(still_open: bool, measurement: bool) -> Option<Vec<Ad>> {
    let (url, ua) = if measurement {
        (format!("{API}/ads.json?v={}{}", env!("CARGO_PKG_VERSION"), if still_open { "&ping=1" } else { "" }), UA)
    } else {
        (format!("{API}/ads.json"), UA_MINIMAL)
    };
    let mut resp = http_agent(ua).get(&url).call().ok()?;
    let catalog: Catalog = resp.body_mut().read_json().ok()?;
    Some(clean(catalog.ads, false))
}

/// A catalog from a file, to try ads out (`SQUIRRELDISK_ADS`). Its pictures
/// are paths relative to the file.
pub fn read_catalog_file(path: &std::path::Path) -> Option<Vec<Ad>> {
    let catalog: Catalog = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    Some(clean(catalog.ads, true))
}

/// Keeps only safe links, short texts, ids usable in a URL path and
/// pictures on this server (`local`: any picture).
fn clean(ads: Vec<Ad>, local: bool) -> Vec<Ad> {
    ads.into_iter()
        .filter(|a| valid_https_url(&a.url) && !a.title.trim().is_empty())
        .filter(|a| !a.id.is_empty() && a.id.len() <= 64 && a.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .map(|mut a| {
            a.title = a.title.chars().take(80).collect();
            a.text = a.text.chars().take(160).collect();
            if !local {
                let ours = |u: &String| u.starts_with(&format!("{API}/")) && valid_https_url(u);
                if !ours(&a.image) {
                    a.image.clear();
                }
                a.images.retain(ours);
            }
            a.images.truncate(4);
            a
        })
        .collect()
}

/// The answer to [`fetch_image`].
pub struct ImageResponse {
    pub body: Vec<u8>,
    pub cache_control: Option<String>,
}

/// `GET <picture>`, at most [`super::images::MAX_BYTES`], strictly same-origin
/// HTTPS without redirects or ETag/Last-Modified tracking headers.
pub fn fetch_image(url: &str, measurement: bool) -> Option<ImageResponse> {
    if !url.starts_with(&format!("{API}/")) || !valid_https_url(url) {
        return None;
    }
    let ua = if measurement { UA } else { UA_MINIMAL };
    let mut resp = http_agent(ua).get(url).call().ok()?;
    if resp.status().as_u16() != 200 {
        return None;
    }
    let cache_control = resp.headers().get("cache-control").and_then(|v| v.to_str().ok()).map(str::to_string);
    let body = resp.body_mut().with_config().limit(super::images::MAX_BYTES).read_to_vec().ok()?;
    Some(ImageResponse { body, cache_control })
}

/// `GET /c/<id>?p=<placement>`: opened in the browser; the server counts
/// the click and redirects to the sponsor. No cookie is set.
pub fn click_redirect(ad_id: &str, placement: &str) -> String {
    format!("{API}/c/{ad_id}?p={placement}")
}

/// Views counted locally and reported as daily totals.
#[derive(Default, serde::Serialize, serde::Deserialize)]
pub struct PendingCounts {
    /// "ad|placement" → views
    counts: HashMap<String, u32>,
    /// Day number (days since 1970) of the last successful report.
    last_report_day: u64,
}

fn today() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() / 86_400).unwrap_or(0)
}

impl PendingCounts {
    fn path() -> Option<std::path::PathBuf> {
        crate::settings::config_dir().map(|d| d.join("sponsor_counts.json"))
    }
    pub fn load() -> Self {
        Self::path().and_then(|p| std::fs::read_to_string(p).ok()).and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
    }
    pub fn save(&self) {
        if let (Some(p), Ok(s)) = (Self::path(), serde_json::to_string(self)) {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            let _ = std::fs::write(p, s);
        }
    }
    pub fn add(&mut self, ad: &str, placement: &str) {
        *self.counts.entry(format!("{ad}|{placement}")).or_insert(0) += 1;
    }
    pub fn totals(&self) -> &HashMap<String, u32> {
        &self.counts
    }
    pub fn clear(&mut self) {
        self.counts.clear();
        self.last_report_day = 0;
        if let Some(p) = Self::path() {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// The only body ever POSTed.
#[derive(serde::Serialize)]
struct ImpressionReport<'a> {
    v: &'a str,
    counts: Vec<Count<'a>>,
}

#[derive(serde::Serialize)]
struct Count<'a> {
    ad: &'a str,
    placement: &'a str,
    n: u32,
}

/// `POST /impressions`: at most once per day, only if measurement is on and there is something to say.
pub fn report_counts_if_due(pending: &Mutex<PendingCounts>, measurement: &AtomicBool) {
    if !measurement.load(Ordering::Relaxed) {
        return;
    }
    let body = {
        let p = pending.lock().unwrap();
        if p.counts.is_empty() || p.last_report_day >= today() {
            return;
        }
        let counts = p
            .counts
            .iter()
            .filter_map(|(k, n)| k.split_once('|').map(|(ad, placement)| (ad.to_string(), placement.to_string(), *n)))
            .collect::<Vec<_>>();
        counts
    };
    let report = ImpressionReport {
        v: env!("CARGO_PKG_VERSION"),
        counts: body.iter().map(|(ad, placement, n)| Count { ad, placement, n: *n }).collect(),
    };
    let ok = http_agent(UA).post(&format!("{API}/impressions")).send_json(&report).map(|r| r.status().is_success()).unwrap_or(false);
    if ok && measurement.load(Ordering::Relaxed) {
        let mut p = pending.lock().unwrap();
        p.counts.clear();
        p.last_report_day = today();
        p.save();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_validation_and_clean() {
        assert!(valid_https_url("https://example.com/path?a=1"));
        assert!(!valid_https_url("http://example.com/"));
        assert!(!valid_https_url("https://"));
        assert!(!valid_https_url("https://user@example.com/"));
        assert!(!valid_https_url("https://example.com/bad url"));
        assert!(!valid_https_url("https://example.com/\"quote\""));
        assert!(!valid_https_url("https://example.com/a\nb"));

        let ads = vec![
            Ad {
                id: "ok-1".into(),
                title: "Sponsor".into(),
                url: "https://sponsor.example/".into(),
                image: format!("{API}/img.png"),
                images: vec![format!("{API}/a.png"), "https://tracker.example/b.png".into(), format!("{API}/c\"d.png")],
                ..Default::default()
            },
            Ad {
                id: "bad-url".into(),
                title: "Bad".into(),
                url: "https://sponsor.example/\"evil".into(),
                ..Default::default()
            },
        ];
        let out = clean(ads, false);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].image, format!("{API}/img.png"));
        assert_eq!(out[0].images, vec![format!("{API}/a.png")]);
    }
}
