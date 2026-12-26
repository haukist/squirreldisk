//! Sponsor network communication is disabled in this fork: no catalog fetches,
//! no image downloads, no hourly pings, no impression reports, and no click
//! redirects are ever sent. Local dev catalogs (`SQUIRRELDISK_ADS`) remain
//! supported without network access.

use super::Ad;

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

/// A catalog from a file, to try ads out (`SQUIRRELDISK_ADS`). Its pictures
/// are paths relative to the file.
pub fn read_catalog_file(path: &std::path::Path) -> Option<Vec<Ad>> {
    let catalog: Catalog = serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()?;
    Some(clean(catalog.ads))
}

/// Keeps only safe links, short texts, and ids matching safe characters.
fn clean(ads: Vec<Ad>) -> Vec<Ad> {
    ads.into_iter()
        .filter(|a| valid_https_url(&a.url) && !a.title.trim().is_empty())
        .filter(|a| !a.id.is_empty() && a.id.len() <= 64 && a.id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))
        .map(|mut a| {
            a.title = a.title.chars().take(80).collect();
            a.text = a.text.chars().take(160).collect();
            a.images.truncate(4);
            a
        })
        .collect()
}

/// Removes legacy sponsor state (`sponsor_counts.json` and `sponsor-images/`)
/// left behind by older versions.
pub fn clear_legacy_state() {
    if let Some(dir) = crate::settings::config_dir() {
        let _ = std::fs::remove_file(dir.join("sponsor_counts.json"));
        let _ = std::fs::remove_dir_all(dir.join("sponsor-images"));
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
                title: "S".repeat(100),
                text: "t".repeat(200),
                url: "https://sponsor.example/".into(),
                image: "img.png".into(),
                images: vec!["1.png".into(), "2.png".into(), "3.png".into(), "4.png".into(), "5.png".into()],
                ..Default::default()
            },
            Ad {
                id: "bad-url".into(),
                title: "Bad".into(),
                url: "https://sponsor.example/\"evil".into(),
                ..Default::default()
            },
            Ad {
                id: "empty-title".into(),
                title: "   ".into(),
                url: "https://sponsor.example/".into(),
                ..Default::default()
            },
            Ad {
                id: "bad/id".into(),
                title: "Bad id".into(),
                url: "https://sponsor.example/".into(),
                ..Default::default()
            },
        ];
        let out = clean(ads);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].title.chars().count(), 80);
        assert_eq!(out[0].text.chars().count(), 160);
        assert_eq!(out[0].image, "img.png");
        assert_eq!(out[0].images.len(), 4);
    }
}
