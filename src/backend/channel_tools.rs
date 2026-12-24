//! Official Helix API helpers for Channel Tools modals:
//! - Edit Stream Info & Commercials (`GET/PATCH /helix/channels`, `GET /helix/search/categories`, `POST /helix/channels/commercial`)
//! - Cross-Ban / Cross-Unban (`GET /helix/moderation/channels`, `POST/DELETE /helix/moderation/bans`)
//! - Custom Rewards Queue (`GET /helix/channel_points/custom_rewards`, `GET/PATCH /helix/channel_points/custom_rewards/redemptions`)
//! - Prediction Creation (`POST /helix/predictions`)

use serde::Deserialize;

use crate::backend::twitch_api::{HelixAuthExt, TWITCH_HTTP_CLIENT, send_helix_idempotent};

#[derive(Clone, Debug, Default)]
pub struct EditableChannelInfo {
    pub broadcaster_id: String,
    pub broadcaster_login: String,
    pub title: String,
    pub game_id: String,
    pub game_name: String,
    pub language: String,
    pub tags: Vec<String>,
    pub is_branded_content: bool,
}

#[derive(Clone, Debug)]
pub struct ChannelInfoPatch {
    pub title: String,
    pub game_id: Option<String>,
    pub language: String,
    pub tags: Vec<String>,
    pub is_branded_content: bool,
}

#[derive(Clone, Debug)]
pub struct TwitchCategory {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct ModeratedChannel {
    pub broadcaster_id: String,
    pub broadcaster_login: String,
    pub broadcaster_name: String,
}

#[derive(Clone, Debug)]
pub struct CrossBanSummary {
    pub succeeded: Vec<String>,
    pub failed: Vec<(String, String)>,
}

#[derive(Clone, Debug)]
pub struct PendingRewardRedemption {
    pub redemption_id: String,
    pub broadcaster_id: String,
    pub reward_id: String,
    pub reward_title: String,
    pub reward_cost: u64,
    pub user_name: String,
    pub user_login: String,
    pub user_input: String,
    pub redeemed_at: String,
}

fn require_token() -> Result<String, String> {
    if crate::backend::settings::get_anonymous_mode() {
        return Err("Sign in to a Twitch account to use this tool.".to_string());
    }
    crate::backend::settings::get_token()
        .filter(|t| !t.trim().is_empty())
        .ok_or_else(|| "No Twitch OAuth token is available. Log in and try again.".to_string())
}

async fn resolve_current_user_id() -> Result<String, String> {
    let username = crate::backend::settings::get_username()
        .filter(|u| !u.trim().is_empty())
        .ok_or_else(|| "No logged-in Twitch username available.".to_string())?;
    crate::backend::twitch_api::get_user_id_cached(&username)
        .await
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Edit Stream Info & Commercials
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct HelixData<T> {
    #[serde(default = "Vec::new")]
    data: Vec<T>,
    #[serde(default)]
    pagination: Option<HelixPagination>,
}

#[derive(Deserialize)]
struct HelixPagination {
    #[serde(default)]
    cursor: Option<String>,
}

#[derive(Deserialize)]
struct ChannelInfoRow {
    #[serde(default)]
    broadcaster_id: String,
    #[serde(default)]
    broadcaster_login: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    game_id: String,
    #[serde(default)]
    game_name: String,
    #[serde(default)]
    broadcaster_language: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    is_branded_content: bool,
}

pub async fn fetch_channel_info(channel: &str) -> Result<EditableChannelInfo, String> {
    let token = require_token()?;
    let login = channel.trim().trim_start_matches('#');
    let broadcaster_id = crate::backend::twitch_api::get_user_id_cached(login).await?;
    let url = format!("https://api.twitch.tv/helix/channels?broadcaster_id={broadcaster_id}");
    let resp = send_helix_idempotent(&token, |t| TWITCH_HTTP_CLIENT.get(&url).helix_auth(t))
        .await
        .map_err(|e| format!("Failed to fetch channel info: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = crate::backend::http::error_body(resp).await;
        return Err(format!("Twitch returned {status}: {body}"));
    }

    let parsed: HelixData<ChannelInfoRow> = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse channel info: {e}"))?;
    let row = parsed
        .data
        .into_iter()
        .next()
        .ok_or_else(|| format!("No channel info returned for #{login}"))?;

    Ok(EditableChannelInfo {
        broadcaster_id: row.broadcaster_id,
        broadcaster_login: row.broadcaster_login,
        title: row.title,
        game_id: row.game_id,
        game_name: row.game_name,
        language: row.broadcaster_language,
        tags: row.tags,
        is_branded_content: row.is_branded_content,
    })
}

#[derive(Deserialize)]
struct CategoryRow {
    id: String,
    name: String,
}

pub async fn search_categories(query: &str) -> Result<Vec<TwitchCategory>, String> {
    let trimmed = query.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let token = require_token()?;
    let mut url = reqwest::Url::parse("https://api.twitch.tv/helix/search/categories")
        .map_err(|e| e.to_string())?;
    url.query_pairs_mut()
        .append_pair("query", trimmed)
        .append_pair("first", "10");
    let url_str = url.to_string();
    let resp = send_helix_idempotent(&token, |t| TWITCH_HTTP_CLIENT.get(&url_str).helix_auth(t))
        .await
        .map_err(|e| format!("Category search failed: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let body = crate::backend::http::error_body(resp).await;
        return Err(format!("Category search returned {status}: {body}"));
    }

    let parsed: HelixData<CategoryRow> = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse categories: {e}"))?;
    Ok(parsed
        .data
        .into_iter()
        .map(|row| TwitchCategory {
            id: row.id,
            name: row.name,
        })
        .collect())
}

pub async fn update_channel_info(
    broadcaster_id: &str,
    patch: ChannelInfoPatch,
) -> Result<(), String> {
    let token = require_token()?;
    let url = format!("https://api.twitch.tv/helix/channels?broadcaster_id={broadcaster_id}");
    let mut body = serde_json::Map::new();
    body.insert("title".to_string(), serde_json::json!(patch.title.trim()));
    if let Some(game_id) = patch.game_id {
        body.insert("game_id".to_string(), serde_json::json!(game_id));
    }
    if !patch.language.trim().is_empty() {
        body.insert(
            "broadcaster_language".to_string(),
            serde_json::json!(patch.language.trim()),
        );
    }
    let tags: Vec<String> = patch
        .tags
        .into_iter()
        .map(|t| t.trim().to_string())
        .filter(|t| !t.is_empty())
        .take(10)
        .collect();
    body.insert("tags".to_string(), serde_json::json!(tags));
    body.insert(
        "is_branded_content".to_string(),
        serde_json::json!(patch.is_branded_content),
    );
    let payload = serde_json::Value::Object(body);

    let resp = send_helix_idempotent(&token, |t| {
        TWITCH_HTTP_CLIENT.patch(&url).helix_auth(t).json(&payload)
    })
    .await
    .map_err(|e| format!("Failed to update stream info: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = crate::backend::http::error_body(resp).await;
        return Err(format!("Failed to update stream info ({status}): {text}"));
    }
    Ok(())
}

pub async fn run_commercial(broadcaster_id: &str, length: u32) -> Result<String, String> {
    let token = require_token()?;
    let length = match length {
        30 | 60 | 90 | 120 | 150 | 180 => length,
        _ => 60,
    };
    let payload = serde_json::json!({
        "broadcaster_id": broadcaster_id,
        "length": length,
    });
    let resp = TWITCH_HTTP_CLIENT
        .post("https://api.twitch.tv/helix/channels/commercial")
        .helix_auth(&token)
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("Commercial request failed: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = crate::backend::http::error_body(resp).await;
        return Err(format!("Commercial failed ({status}): {text}"));
    }
    Ok(format!("Started a {length}s commercial."))
}

// ---------------------------------------------------------------------------
// Cross-Ban / Cross-Unban
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct ModeratedChannelRow {
    broadcaster_id: String,
    broadcaster_login: String,
    broadcaster_name: String,
}

pub async fn fetch_moderated_channels() -> Result<Vec<ModeratedChannel>, String> {
    let token = require_token()?;
    let user_id = resolve_current_user_id().await?;
    let mut channels = Vec::new();
    let mut cursor: Option<String> = None;

    for _page in 0..5 {
        let mut url = reqwest::Url::parse("https://api.twitch.tv/helix/moderation/channels")
            .map_err(|e| e.to_string())?;
        url.query_pairs_mut()
            .append_pair("user_id", &user_id)
            .append_pair("first", "100");
        if let Some(ref c) = cursor {
            url.query_pairs_mut().append_pair("after", c);
        }
        let url_str = url.to_string();
        let resp =
            send_helix_idempotent(&token, |t| TWITCH_HTTP_CLIENT.get(&url_str).helix_auth(t))
                .await
                .map_err(|e| format!("Failed to fetch moderated channels: {e}"))?;

        if !resp.status().is_success() {
            let status = resp.status();
            let text = crate::backend::http::error_body(resp).await;
            return Err(
                match crate::backend::auth::missing_scope_advice(status.as_u16(), &text) {
                    Some(advice) => format!("Could not list the channels you moderate: {advice}"),
                    None => format!("Moderated channels returned {status}: {text}"),
                },
            );
        }

        let parsed: HelixData<ModeratedChannelRow> = resp
            .json()
            .await
            .map_err(|e| format!("Failed to parse moderated channels: {e}"))?;
        for row in parsed.data {
            channels.push(ModeratedChannel {
                broadcaster_id: row.broadcaster_id,
                broadcaster_login: row.broadcaster_login,
                broadcaster_name: row.broadcaster_name,
            });
        }
        cursor = parsed
            .pagination
            .and_then(|p| p.cursor)
            .filter(|c| !c.is_empty());
        if cursor.is_none() {
            break;
        }
    }

    channels.sort_by(|a, b| {
        a.broadcaster_login
            .to_ascii_lowercase()
            .cmp(&b.broadcaster_login.to_ascii_lowercase())
    });
    Ok(channels)
}

pub async fn execute_cross_ban(
    target_login: &str,
    channels: Vec<ModeratedChannel>,
    reason: Option<String>,
    unban: bool,
) -> Result<CrossBanSummary, String> {
    let target = target_login.trim().trim_start_matches('@');
    if target.is_empty() {
        return Err("Enter a target Twitch username.".to_string());
    }
    if channels.is_empty() {
        return Err("Select at least one moderated channel.".to_string());
    }

    let token = require_token()?;
    let moderator_id = resolve_current_user_id().await?;
    let target_user_id = crate::backend::twitch_api::get_user_id_cached(target).await?;
    let reason_trimmed = reason
        .map(|r| r.trim().to_string())
        .filter(|r| !r.is_empty());

    let mut summary = CrossBanSummary {
        succeeded: Vec::new(),
        failed: Vec::new(),
    };

    for ch in channels {
        let resp = if unban {
            let url = format!(
                "https://api.twitch.tv/helix/moderation/bans?broadcaster_id={}&moderator_id={}&user_id={}",
                ch.broadcaster_id, moderator_id, target_user_id
            );
            TWITCH_HTTP_CLIENT
                .delete(&url)
                .helix_auth(&token)
                .send()
                .await
        } else {
            let url = format!(
                "https://api.twitch.tv/helix/moderation/bans?broadcaster_id={}&moderator_id={}",
                ch.broadcaster_id, moderator_id
            );
            let mut data = serde_json::json!({ "user_id": target_user_id });
            if let Some(ref r) = reason_trimmed {
                data["reason"] = serde_json::json!(r);
            }
            let body = serde_json::json!({ "data": data });
            TWITCH_HTTP_CLIENT
                .post(&url)
                .helix_auth(&token)
                .json(&body)
                .send()
                .await
        };

        match resp {
            Ok(r) if r.status().is_success() => summary.succeeded.push(ch.broadcaster_login),
            Ok(r) => {
                let status = r.status();
                let text = crate::backend::http::error_body(r).await;
                summary
                    .failed
                    .push((ch.broadcaster_login, format!("{status}: {text}")));
            }
            Err(e) => summary.failed.push((ch.broadcaster_login, e.to_string())),
        }
    }

    Ok(summary)
}

// ---------------------------------------------------------------------------
// Custom Rewards Queue
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct CustomRewardRow {
    id: String,
    title: String,
    #[serde(default)]
    cost: u64,
}

#[derive(Deserialize)]
struct RewardRedemptionRow {
    id: String,
    #[serde(default)]
    user_login: String,
    #[serde(default)]
    user_name: String,
    #[serde(default)]
    user_input: String,
    #[serde(default)]
    redeemed_at: String,
}

pub async fn fetch_custom_rewards_queue(
    channel: &str,
) -> Result<Vec<PendingRewardRedemption>, String> {
    let token = require_token()?;
    let login = channel.trim().trim_start_matches('#');
    let broadcaster_id = crate::backend::twitch_api::get_user_id_cached(login).await?;

    let rewards_url = format!(
        "https://api.twitch.tv/helix/channel_points/custom_rewards?broadcaster_id={broadcaster_id}"
    );
    let resp = send_helix_idempotent(&token, |t| {
        TWITCH_HTTP_CLIENT.get(&rewards_url).helix_auth(t)
    })
    .await
    .map_err(|e| format!("Failed to fetch custom rewards: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = crate::backend::http::error_body(resp).await;
        return Err(format!(
            "Custom rewards returned {status} (broadcaster + channel:manage:redemptions required): {text}"
        ));
    }

    let rewards: HelixData<CustomRewardRow> = resp
        .json()
        .await
        .map_err(|e| format!("Failed to parse custom rewards: {e}"))?;

    let mut queue = Vec::new();
    for reward in rewards.data.into_iter().take(25) {
        let red_url = format!(
            "https://api.twitch.tv/helix/channel_points/custom_rewards/redemptions?broadcaster_id={broadcaster_id}&reward_id={}&status=UNFULFILLED&first=25",
            reward.id
        );
        let Ok(red_resp) =
            send_helix_idempotent(&token, |t| TWITCH_HTTP_CLIENT.get(&red_url).helix_auth(t)).await
        else {
            continue;
        };
        if !red_resp.status().is_success() {
            continue;
        }
        let Ok(parsed) = red_resp.json::<HelixData<RewardRedemptionRow>>().await else {
            continue;
        };
        for item in parsed.data {
            queue.push(PendingRewardRedemption {
                redemption_id: item.id,
                broadcaster_id: broadcaster_id.clone(),
                reward_id: reward.id.clone(),
                reward_title: reward.title.clone(),
                reward_cost: reward.cost,
                user_name: item.user_name,
                user_login: item.user_login,
                user_input: item.user_input,
                redeemed_at: item.redeemed_at,
            });
        }
    }

    queue.sort_by(|a, b| a.redeemed_at.cmp(&b.redeemed_at));
    Ok(queue)
}

pub async fn update_redemption_status(
    broadcaster_id: &str,
    reward_id: &str,
    redemption_id: &str,
    fulfill: bool,
) -> Result<(), String> {
    let token = require_token()?;
    let url = format!(
        "https://api.twitch.tv/helix/channel_points/custom_rewards/redemptions?broadcaster_id={broadcaster_id}&reward_id={reward_id}&id={redemption_id}"
    );
    let status_value = if fulfill { "FULFILLED" } else { "CANCELED" };
    let body = serde_json::json!({ "status": status_value });

    let resp = TWITCH_HTTP_CLIENT
        .patch(&url)
        .helix_auth(&token)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Failed to update redemption: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = crate::backend::http::error_body(resp).await;
        return Err(format!("Twitch returned {status}: {text}"));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Prediction Creation
// ---------------------------------------------------------------------------

pub async fn create_prediction(
    channel: &str,
    title: &str,
    outcomes: Vec<String>,
    duration_secs: u32,
) -> Result<String, String> {
    let title = title.trim();
    if title.is_empty() {
        return Err("Enter a prediction title.".to_string());
    }
    let outcomes: Vec<serde_json::Value> = outcomes
        .into_iter()
        .map(|o| o.trim().to_string())
        .filter(|o| !o.is_empty())
        .take(10)
        .map(|o| serde_json::json!({ "title": o }))
        .collect();
    if outcomes.len() < 2 {
        return Err("Enter at least 2 prediction outcomes.".to_string());
    }

    let token = require_token()?;
    let login = channel.trim().trim_start_matches('#');
    let broadcaster_id = crate::backend::twitch_api::get_user_id_cached(login).await?;
    let window = duration_secs.clamp(30, 1800);
    let body = serde_json::json!({
        "broadcaster_id": broadcaster_id,
        "title": title,
        "outcomes": outcomes,
        "prediction_window": window,
    });

    let resp = TWITCH_HTTP_CLIENT
        .post("https://api.twitch.tv/helix/predictions")
        .helix_auth(&token)
        .json(&body)
        .send()
        .await
        .map_err(|e| format!("Prediction request failed: {e}"))?;

    if !resp.status().is_success() {
        let status = resp.status();
        let text = crate::backend::http::error_body(resp).await;
        return Err(format!("Twitch rejected prediction ({status}): {text}"));
    }
    Ok(format!("Started prediction \"{title}\" ({window}s)."))
}
