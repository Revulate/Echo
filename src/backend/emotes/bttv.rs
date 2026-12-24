//! BetterTTV global and channel emotes: response types, fetchers and conversion.

use super::*;

#[derive(Deserialize)]
struct BTTVEmote {
    id: String,
    code: String,
    #[serde(default)]
    animated: bool,
    #[serde(default)]
    modifier: bool,
    #[serde(default)]
    width: Option<u32>,
    #[serde(default)]
    height: Option<u32>,
}

#[derive(Deserialize)]
struct BTTVChannelResponse {
    #[serde(rename = "channelEmotes")]
    channel_emotes: Vec<BTTVEmote>,
    #[serde(rename = "sharedEmotes")]
    shared_emotes: Vec<BTTVEmote>,
}

/// A channel's BTTV emotes as the API listed them.
pub(super) struct BttvChannelList {
    pub(super) emotes: Vec<Emote>,
    /// When BTTV made the list. Its caches answer with lists up to 15 minutes
    /// old.
    pub(super) generated_at: Instant,
}

pub(super) async fn fetch_bttv_global() -> Result<Vec<Emote>, String> {
    BTTV_LIMITER.until_ready().await;
    let resp = fetch_with_retry_str(
        &EMOTE_HTTP_CLIENT,
        api::bttv::GLOBAL_EMOTES,
        EMOTE_MAX_RETRY_AFTER,
        Some(&BTTV_LIMITER),
    )
    .await?;
    if !resp.status().is_success() {
        return Err(format!(
            "BTTV global emotes returned status: {}",
            resp.status()
        ));
    }
    let emotes: Vec<BTTVEmote> = resp.json().await.map_err(|e| e.to_string())?;
    Ok(convert_bttv_emotes(emotes, None))
}

pub(super) async fn fetch_bttv_channel(
    channel_id: &str,
    channel_login: &str,
) -> Result<BttvChannelList, String> {
    BTTV_LIMITER.until_ready().await;

    let url = api::bttv::channel(channel_id);
    let requested_at = Instant::now();
    let resp = fetch_with_retry_str(
        &EMOTE_HTTP_CLIENT,
        &url,
        EMOTE_MAX_RETRY_AFTER,
        Some(&BTTV_LIMITER),
    )
    .await?;
    let generated_at = instant_before(requested_at, cached_for(resp.headers()));

    // BTTV answers 404 for a channel that has never set up BTTV emotes.
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(BttvChannelList {
            emotes: Vec::new(),
            generated_at,
        });
    }
    if !resp.status().is_success() {
        return Err(format!(
            "BTTV channel API returned status: {}",
            resp.status()
        ));
    }

    let response: BTTVChannelResponse = resp.json().await.map_err(|e| e.to_string())?;

    let mut emotes = convert_bttv_emotes(response.channel_emotes, Some(channel_login));
    emotes.extend(convert_bttv_emotes(
        response.shared_emotes,
        Some(channel_login),
    ));
    Ok(BttvChannelList {
        emotes,
        generated_at,
    })
}

/// How long ago a cached response was made. `Age` says so, except in the first
/// answer the outer cache gives for a list it took from BTTV's own cache;
/// there only an `Expires` closer than `max-age` shows it.
fn cached_for(headers: &reqwest::header::HeaderMap) -> Duration {
    use reqwest::header::{AGE, CACHE_CONTROL, DATE, EXPIRES};

    let text = |name| headers.get(name)?.to_str().ok();
    let date = |name| chrono::DateTime::parse_from_rfc2822(text(name)?).ok();
    let age: u64 = text(AGE)
        .and_then(|age| age.trim().parse().ok())
        .unwrap_or(0);
    let max_age = headers
        .get_all(CACHE_CONTROL)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .find_map(|directive| {
            directive
                .trim()
                .strip_prefix("max-age=")?
                .parse::<i64>()
                .ok()
        });
    let used = (|| Some(max_age? - (date(EXPIRES)? - date(DATE)?).num_seconds()))().unwrap_or(0);
    Duration::from_secs(age.max(u64::try_from(used).unwrap_or(0)))
}

/// The instant `age` before `at`, or the earliest one that exists: on a PC
/// that started later than that, still before anything Echo has seen.
fn instant_before(at: Instant, age: Duration) -> Instant {
    const LONGEST: u64 = 24 * 60 * 60;
    (0..=age.as_secs().min(LONGEST))
        .rev()
        .find_map(|secs| at.checked_sub(Duration::from_secs(secs)))
        .unwrap_or(at)
}

/// The emote in a live update, which has the fields of a listed emote except
/// that an animated one may be told only by its image type.
pub(super) fn parse_live_emote(value: &serde_json::Value) -> Option<Emote> {
    let mut emote = BTTVEmote::deserialize(value).ok()?;
    if emote.code.is_empty() {
        return None;
    }
    emote.animated |= value.get("imageType").and_then(serde_json::Value::as_str) == Some("gif");
    convert_bttv_emotes(vec![emote], None).pop()
}

/// Build BTTV emote CDN URL for a given scale (1x, 2x, 3x).
#[inline]
fn bttv_emote_url(id: &str, scale: &str) -> String {
    const BTTV_CDN: &str = "https://cdn.betterttv.net/emote";
    format!("{BTTV_CDN}/{id}/{scale}")
}

fn convert_bttv_emotes(emotes: Vec<BTTVEmote>, channel: Option<&str>) -> Vec<Emote> {
    let channel_arc: Option<Arc<str>> = channel.map(Arc::from);
    emotes
        .into_iter()
        .map(|e| {
            let is_animated = e.animated;
            let (width, height) = match (e.width, e.height) {
                (Some(width), Some(height)) if width > 0 && height > 0 => {
                    (Some(width), Some(height))
                }
                _ => (None, None),
            };
            let url_1x: Arc<str> = Arc::from(bttv_emote_url(&e.id, "1x"));
            let url_2x: Arc<str> = Arc::from(bttv_emote_url(&e.id, "2x"));
            let url_4x: Arc<str> = Arc::from(bttv_emote_url(&e.id, "3x"));
            let bttv_mod_flags = if e.modifier {
                echo_emote_core::emote_modifiers::bttv_flags_for_code(&e.code)
            } else {
                0
            };
            let (modifier_flags, modifier_placement, modifier_source) =
                if (bttv_mod_flags & echo_emote_core::emote_modifiers::SUPPORTED) != 0 {
                    (
                        bttv_mod_flags,
                        echo_emote_core::EmoteModifierPlacement::Prefix,
                        echo_emote_core::EmoteModifierSource::BetterTTV,
                    )
                } else {
                    (
                        0,
                        echo_emote_core::EmoteModifierPlacement::None,
                        echo_emote_core::EmoteModifierSource::None,
                    )
                };
            Emote {
                id: Arc::from(e.id),
                name: Arc::from(e.code),
                url: Arc::clone(&url_1x),
                provider: EmoteProvider::BTTV,
                channel: channel_arc.clone(),
                original_name: None,
                creator_name: None,
                twitch_owner_login: None,
                twitch_owner_id: None,
                twitch_emote_type: None,
                url_1x: Some(url_1x),
                url_2x: Some(url_2x),
                url_4x: Some(url_4x),
                zero_width: false,
                is_animated,
                width,
                height,
                modifier_flags,
                modifier_placement,
                modifier_source,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    #[test]
    fn the_age_of_a_cached_list_comes_from_whichever_header_tells_it() {
        let age = |headers: &[(&'static str, &'static str)]| {
            let mut map = reqwest::header::HeaderMap::new();
            for (name, value) in headers {
                map.append(*name, reqwest::header::HeaderValue::from_static(value));
            }
            cached_for(&map).as_secs()
        };
        let date = ("date", "Thu, 24 Dec 2026 08:49:06 GMT");
        let max_age = ("cache-control", "max-age=300");
        let stale = ("cache-control", "stale-while-revalidate=600");
        assert_eq!(age(&[]), 0);
        assert_eq!(age(&[("age", "35")]), 35);
        // Made now, taken from the inner cache, and served past its lifetime.
        for (expires, used) in [
            ("Thu, 24 Dec 2026 08:54:06 GMT", 0),
            ("Thu, 24 Dec 2026 08:52:26 GMT", 100),
            ("Thu, 24 Dec 2026 08:48:34 GMT", 332),
        ] {
            assert_eq!(age(&[date, max_age, stale, ("expires", expires)]), used);
        }
        let expires = ("expires", "Thu, 24 Dec 2026 08:52:26 GMT");
        assert_eq!(age(&[date, max_age, expires, ("age", "161")]), 161);
        assert_eq!(age(&[date, expires]), 0);
        assert_eq!(age(&[date, max_age, ("expires", "0")]), 0);
    }

    #[test]
    fn an_age_beyond_the_clock_gives_its_earliest_instant() {
        let now = Instant::now();
        let second = Duration::from_secs(1);
        assert_eq!(instant_before(now, Duration::ZERO), now);
        let earliest = instant_before(now, Duration::MAX);
        assert!(earliest <= now);
        assert!(
            earliest.checked_sub(second).is_none()
                || now - earliest == Duration::from_secs(24 * 60 * 60)
        );
    }
}
