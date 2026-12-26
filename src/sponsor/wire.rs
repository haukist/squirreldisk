//! Sponsor network communication is disabled in this fork: no catalog fetches,
//! no image downloads, no hourly pings, no impression reports, and no click
//! redirects are ever sent. Local dev catalogs (`SQUIRRELDISK_ADS`) remain
//! supported without network access.

use super::Ad;
use std::collections::HashMap;
use std::sync::atomic::AtomicBool;
use std::sync::Mutex;

pub const API: &str = "https://www.squirreldisk.com";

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

/// Disabled: sponsor network requests are never sent.
pub fn fetch_catalog(_still_open: bool, _measurement: bool) -> Option<Vec<Ad>> {
    None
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
#[allow(dead_code)]
pub struct ImageResponse {
    pub body: Vec<u8>,
    pub cache_control: Option<String>,
}

/// Disabled: sponsor image network requests are never sent.
pub fn fetch_image(_url: &str, _measurement: bool) -> Option<ImageResponse> {
    None
}

/// Disabled: click redirects are never sent.
#[allow(dead_code)]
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

#[allow(dead_code)]
fn today() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs() / 86_400).unwrap_or(0)
}

#[allow(dead_code)]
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

/// Disabled: sponsor impression reports are never sent.
#[allow(dead_code)]
pub fn report_counts_if_due(_pending: &Mutex<PendingCounts>, _measurement: &AtomicBool) {}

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
