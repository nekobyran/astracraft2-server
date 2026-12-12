//! Cached checks of releases containing the standalone server binary.

use serde::Serialize;

#[derive(Clone, Serialize)]
pub(crate) struct ReleaseStatus {
    status: &'static str,
    local_tag: Option<String>,
    release_tag: Option<String>,
    repository: Option<String>,
    checked_at: Option<i64>,
}

fn local_tag() -> Option<String> {
    option_env!("ASTRACRAFT_BACKEND_RELEASE_TAG")
        .filter(|tag| !tag.is_empty())
        .map(str::to_owned)
}

#[cfg(any(windows, target_os = "linux"))]
mod desktop {
    use super::{ReleaseStatus, local_tag};
    use serde_json::Value;
    use std::io::Read;
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    const DEFAULT_REPOSITORY: &str = "nekobyran/multiple-universe-server";
    const CACHE_TTL: Duration = Duration::from_secs(300);

    struct Cache {
        result: ReleaseStatus,
        checked: Option<Instant>,
        running: bool,
    }

    static CACHE: OnceLock<Mutex<Cache>> = OnceLock::new();

    fn valid_repository(repository: &str) -> bool {
        let Some((owner, name)) = repository.split_once('/') else {
            return false;
        };
        [owner, name].iter().all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        })
    }

    pub(crate) fn status() -> ReleaseStatus {
        let configured_repository = std::env::var("ASTRACRAFT_BACKEND_RELEASE_REPOSITORY").ok();
        let repository = configured_repository
            .as_deref()
            .unwrap_or(DEFAULT_REPOSITORY)
            .trim()
            .to_owned();
        let token = std::env::var("ASTRACRAFT_BACKEND_RELEASE_TOKEN")
            .ok()
            .filter(|token| !token.is_empty());
        let empty = |status| ReleaseStatus {
            status,
            local_tag: local_tag(),
            release_tag: None,
            repository: Some(repository.clone()),
            checked_at: None,
        };
        if !valid_repository(&repository) || (configured_repository.is_none() && token.is_none()) {
            return empty("not_configured");
        }
        let cache = CACHE.get_or_init(|| {
            Mutex::new(Cache {
                result: empty("checking"),
                checked: None,
                running: false,
            })
        });
        let mut state = cache.lock().unwrap();
        if !state.running
            && state
                .checked
                .is_none_or(|checked| checked.elapsed() >= CACHE_TTL)
        {
            state.running = true;
            std::thread::spawn(move || {
                let mut result = ReleaseStatus {
                    status: "unreachable",
                    local_tag: local_tag(),
                    release_tag: None,
                    repository: Some(repository.clone()),
                    checked_at: Some(crate::admin::now_seconds()),
                };
                if let Ok(release_tag) = fetch_releases(&repository, token.as_deref()) {
                    if let Some(tag) = release_tag {
                        result.status = compare_tags(result.local_tag.as_deref(), &tag);
                        result.release_tag = Some(tag);
                    } else {
                        result.status = "no_release";
                    }
                }
                result.checked_at = Some(crate::admin::now_seconds());
                let mut state = CACHE.get().unwrap().lock().unwrap();
                state.result = result;
                state.checked = Some(Instant::now());
                state.running = false;
            });
        }
        state.result.clone()
    }

    fn fetch_releases(repository: &str, token: Option<&str>) -> Result<Option<String>, ()> {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(8))
            .redirects(0)
            .build();
        let mut page = 1;
        loop {
            let url = format!(
                "https://api.github.com/repos/{repository}/releases?per_page=100&page={page}"
            );
            let mut request = agent
                .get(&url)
                .set("User-Agent", "astracraft2-server-linux-x86_64.tar.gz")
                .set("Accept", "application/vnd.github+json");
            if let Some(token) = token {
                request = request.set("Authorization", &format!("Bearer {token}"));
            }
            let response = match request.clone().call() {
                Err(ureq::Error::Transport(_)) | Err(ureq::Error::Status(500..=599, _)) => {
                    request.call()
                }
                result => result,
            }
            .map_err(|_| ())?;
            let releases: Value =
                serde_json::from_reader(response.into_reader().take(8 * 1024 * 1024))
                    .map_err(|_| ())?;
            let count = releases.as_array().ok_or(())?.len();
            if let Some(tag) = select_release(&releases) {
                return Ok(Some(tag));
            }
            if count < 100 {
                return Ok(None);
            }
            page += 1;
        }
    }

    pub(super) fn select_release(releases: &Value) -> Option<String> {
        releases.as_array()?.iter().find_map(|release| {
            if release.get("draft")?.as_bool()? || release.get("prerelease")?.as_bool()? {
                return None;
            }
            let has_server = release.get("assets")?.as_array()?.iter().any(|asset| {
                asset.get("name").and_then(Value::as_str) == Some("astracraft2-server-linux-x86_64.tar.gz")
            });
            has_server
                .then(|| release.get("tag_name")?.as_str().map(str::to_owned))
                .flatten()
        })
    }

    fn release_key(tag: &str) -> Option<(&str, u32, u32)> {
        let (prefix, last) = tag.rsplit_once('-')?;
        let (lineage, date, revision) = if let Some(revision) = last.strip_prefix('r') {
            let (lineage, date) = prefix.rsplit_once('-')?;
            (lineage, date, revision.parse().ok()?)
        } else {
            (prefix, last, 0)
        };
        let version = lineage.strip_prefix('v')?;
        if date.len() != 8
            || !date.bytes().all(|c| c.is_ascii_digit())
            || version.split('.').count() != 3
            || !version
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|c| c.is_ascii_digit()))
        {
            return None;
        }
        Some((lineage, date.parse().ok()?, revision))
    }

    pub(super) fn compare_tags(current: Option<&str>, published: &str) -> &'static str {
        let Some(current) = current else {
            return "not_comparable";
        };
        if current == published {
            return "up_to_date";
        }
        match (release_key(current), release_key(published)) {
            (Some((lineage, date, revision)), Some((other, latest_date, latest_revision)))
                if lineage == other =>
            {
                if (date, revision) < (latest_date, latest_revision) {
                    "update_available"
                } else {
                    "up_to_date"
                }
            }
            _ => "not_comparable",
        }
    }
}

#[cfg(any(windows, target_os = "linux"))]
pub(crate) use desktop::status;

#[cfg(not(any(windows, target_os = "linux")))]
pub(crate) fn status() -> ReleaseStatus {
    ReleaseStatus {
        status: "not_configured",
        local_tag: local_tag(),
        release_tag: None,
        repository: None,
        checked_at: None,
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests {
    use super::desktop::{compare_tags, select_release};
    use serde_json::json;

    #[test]
    fn release_selection_uses_published_backend_assets_only() {
        let releases = json!([
            {"tag_name":"data-12", "draft":false, "prerelease":false,
             "assets":[{"name":"data.zip"}]},
            {"tag_name":"v0.100.378-20261115-r21", "draft":true, "prerelease":false,
             "assets":[{"name":"astracraft2-server-linux-x86_64.tar.gz"}]},
            {"tag_name":"v0.100.378-20261114-r20", "draft":false, "prerelease":false,
             "assets":[{"name":"astracraft2-server-linux-x86_64.tar.gz"}]}
        ]);
        assert_eq!(
            select_release(&releases).as_deref(),
            Some("v0.100.378-20261114-r20")
        );
        assert_eq!(select_release(&json!([])), None);
    }

    #[test]
    fn release_tags_compare_only_the_same_backend_release_lineage() {
        assert_eq!(
            compare_tags(Some("v0.100.378-20261113-r19"), "v0.100.378-20261114-r20"),
            "update_available"
        );
        assert_eq!(
            compare_tags(Some("v0.100.378-20261114-r20"), "v0.100.378-20261114-r20"),
            "up_to_date"
        );
        assert_eq!(
            compare_tags(Some("v0.100.378-20261115-r21"), "v0.100.378-20261114-r20"),
            "up_to_date"
        );
        assert_eq!(
            compare_tags(None, "v0.100.378-20261114-r20"),
            "not_comparable"
        );
        assert_eq!(
            compare_tags(Some("0.1.0"), "v0.100.378-20261114-r20"),
            "not_comparable"
        );
        assert_eq!(
            compare_tags(Some("v0.101.0-20261113-r19"), "v0.100.378-20261114-r20"),
            "not_comparable"
        );
    }
}
