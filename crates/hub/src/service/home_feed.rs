use std::sync::Arc;

use gpui::RenderImage;

use crate::service::installer_service::{is_nightly, GitHubRelease, ENGINE_REPO};

#[derive(Clone)]
pub struct HomeSlide {
    pub kind: String,
    pub title: String,
    pub description: String,
    pub date: String,
    pub url: String,
    pub image: Option<Arc<RenderImage>>,
}

/// The home page slides, without covers, and each slide's cover URL (empty when
/// it has none).
pub struct HomeFeed {
    pub slides: Vec<HomeSlide>,
    pub image_urls: Vec<String>,
}

/// Fetch the public blog previews and current engine releases using the
/// launcher's bundled TLS backend. Covers are fetched separately
/// ([`load_cover_blocking`]) so the text never waits for them.
pub fn load_home_feed_blocking() -> HomeFeed {
    // The two sources are independent: fetch them side by side.
    let (posts, releases) = std::thread::scope(|scope| {
        let releases = scope.spawn(load_release_slides);
        (load_blog_slides(), releases.join().unwrap_or_default())
    });

    let (mut slides, mut image_urls): (Vec<_>, Vec<_>) = posts.into_iter().unzip();
    image_urls.resize(slides.len() + releases.len(), String::new());
    slides.extend(releases);
    HomeFeed { slides, image_urls }
}

/// Download and decode one cover off the UI thread, so slide changes never
/// block it.
pub fn load_cover_blocking(url: &str) -> Option<Arc<RenderImage>> {
    fetch_image(&client()?, url)
}

fn client() -> Option<reqwest::blocking::Client> {
    reqwest_client::apply_bundled_tls_blocking(reqwest::blocking::Client::builder())
        .user_agent("Pulsar-Hub/1.0")
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|error| tracing::warn!("Could not create home feed client: {error}"))
        .ok()
}

fn load_blog_slides() -> Vec<(HomeSlide, String)> {
    let Some(client) = client() else {
        return Vec::new();
    };
    let mut slides = Vec::new();
    match client
        .get("https://pulsarnative.com/blog/blog-preview.json")
        .send()
        .and_then(|response| response.error_for_status())
        .and_then(|response| response.json::<Vec<serde_json::Value>>())
    {
        Ok(posts) => {
            for post in posts
                .into_iter()
                .filter(|post| {
                    !post
                        .get("draft")
                        .and_then(|value| value.as_bool())
                        .unwrap_or(false)
                })
                .take(5)
            {
                let title = json_text(&post, "title");
                let url = json_text(&post, "url");
                if title.is_empty() || url.is_empty() {
                    continue;
                }
                let image_url = json_text(&post, "thumbnail");
                let slide = HomeSlide {
                    kind: "Pulsar Blog".into(),
                    title,
                    description: json_text(&post, "description"),
                    date: json_text(&post, "date"),
                    url,
                    image: None,
                };
                slides.push((slide, image_url));
            }
        }
        Err(error) => tracing::warn!("Could not load Pulsar blog previews: {error}"),
    }
    slides
}

fn load_release_slides() -> Vec<HomeSlide> {
    use crate::service::installer_service::fetch_repo_releases_blocking;
    match fetch_repo_releases_blocking(ENGINE_REPO, 1) {
        Ok(releases) => release_slides(releases),
        Err(error) => {
            tracing::warn!("Could not load engine releases for home: {error}");
            Vec::new()
        }
    }
}

/// The news slides for the newest three releases. Nightlies are left out: one is published
/// every few hours.
fn release_slides(releases: Vec<GitHubRelease>) -> Vec<HomeSlide> {
    releases
        .into_iter()
        .filter(|release| !is_nightly(&release.tag_name))
        .take(3)
        .map(|release| {
            let title = if release.name.trim().is_empty() {
                release.tag_name.clone()
            } else {
                release.name
            };
            HomeSlide {
                kind: "Pulsar Engine Release".into(),
                title,
                description: strip_markdown(&release.body),
                date: release.published_at.chars().take(10).collect(),
                url: format!(
                    "https://github.com/{ENGINE_REPO}/releases/tag/{}",
                    release.tag_name
                ),
                image: None,
            }
        })
        .collect()
}

fn json_text(value: &serde_json::Value, key: &str) -> String {
    value
        .get(key)
        .and_then(|field| field.as_str())
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn fetch_image(client: &reqwest::blocking::Client, url: &str) -> Option<Arc<RenderImage>> {
    if url.is_empty() {
        return None;
    }
    let bytes = client
        .get(url)
        .send()
        .ok()?
        .error_for_status()
        .ok()?
        .bytes()
        .ok()?;
    let rgba = image::load_from_memory(&bytes).ok()?.into_rgba8();
    let frame = image::Frame::new(rgba);
    Some(Arc::new(RenderImage::new(smallvec::smallvec![frame])))
}

fn strip_markdown(body: &str) -> String {
    let cleaned = body
        .lines()
        .map(|line| line.trim_start_matches('#').trim())
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    cleaned.chars().take(360).collect()
}

#[cfg(test)]
mod tests {
    // Not `super::*`: GPUI exports a `test` attribute of its own.
    use super::{release_slides, GitHubRelease};

    #[test]
    fn nightlies_are_not_news() {
        let releases = ["nightly-a", "v0.3.2", "nightly-b", "v0.3.1", "v0.3.0", "v0.2.42"]
            .map(|tag| GitHubRelease {
                tag_name: tag.to_string(),
                name: String::new(),
                body: String::new(),
                assets: Vec::new(),
                prerelease: tag.starts_with("nightly-"),
                published_at: String::new(),
            });
        let titles: Vec<String> = release_slides(releases.to_vec())
            .into_iter()
            .map(|slide| slide.title)
            .collect();
        assert_eq!(titles, ["v0.3.2", "v0.3.1", "v0.3.0"]);
    }
}
