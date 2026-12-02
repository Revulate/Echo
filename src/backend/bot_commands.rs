//! Lazy-loaded Supibot (`$` / `$$`) and Potat (`#`) bot command catalogs for
//! chat input autocomplete.
//!
//! Nothing is fetched at startup or on channel join: each catalog (and each
//! Potat per-channel record) is requested lazily the first time the user types
//! a matching bot command prefix in a Twitch channel. Disk caches route
//! exclusively through `crate::storage_roots::cache_root()`.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use serde::Deserialize;

use crate::backend::http;

const POTAT_CATALOG_URL: &str = "https://api.potat.app/help";
const POTAT_USER_URL_PREFIX: &str = "https://api.potat.app/users/";
const SUPIBOT_COMMANDS_URL: &str = "https://supinic.com/api/bot/command/list/";
const SUPIBOT_CHANNELS_URL: &str = "https://supinic.com/api/bot/channel/list?platformName=twitch";
const SUPIBOT_USER_ALIAS_PREFIX: &str = "https://supinic.com/api/bot/user/";

const MAX_CATALOG_BYTES: usize = 2 * 1024 * 1024;
const MAX_CHANNELS_BYTES: usize = 8 * 1024 * 1024;
const REFRESH_TTL: Duration = Duration::from_secs(30 * 60);
const RETRY_COOLDOWN: Duration = Duration::from_secs(60);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Clone, Debug)]
pub struct BotCommandEntry {
    pub prefix: String,
    pub name: String,
    pub description: String,
    pub is_alias: bool,
    pub is_user_alias: bool,
}

#[derive(Default)]
struct FetchMeta {
    in_flight: bool,
    cache_checked: bool,
    last_fetched: Option<Instant>,
    last_failed: Option<Instant>,
}

impl FetchMeta {
    fn should_fetch(&self) -> bool {
        if self.in_flight {
            return false;
        }
        if let Some(fetched) = self.last_fetched
            && fetched.elapsed() < REFRESH_TTL
        {
            return false;
        }
        if let Some(failed) = self.last_failed
            && failed.elapsed() < RETRY_COOLDOWN
        {
            return false;
        }
        true
    }
}

#[derive(Default)]
struct PotatChannelState {
    meta: FetchMeta,
    joined: bool,
    prefixes: Vec<String>,
    commands: Vec<BotCommandEntry>,
}

#[derive(Default)]
struct BotCommandStore {
    potat_meta: FetchMeta,
    potat_commands: Vec<BotCommandEntry>,
    potat_channels: HashMap<String, PotatChannelState>,

    supibot_meta: FetchMeta,
    supibot_commands: Vec<BotCommandEntry>,
    supibot_channels_meta: FetchMeta,
    supibot_channels: HashSet<String>,
    supibot_aliases_login: String,
    supibot_aliases_meta: FetchMeta,
    supibot_user_aliases: Vec<BotCommandEntry>,
}

static STORE: LazyLock<Mutex<BotCommandStore>> =
    LazyLock::new(|| Mutex::new(BotCommandStore::default()));

static BOT_HTTP_CLIENT: LazyLock<http::TimedClientCache> = LazyLock::new(|| {
    http::TimedClientCache::new(
        &crate::backend::twitch_api::TWITCH_HTTP_CLIENT,
        REQUEST_TIMEOUT,
    )
});

fn cache_file_path(file_name: &str) -> Option<PathBuf> {
    crate::storage_roots::cache_root().map(|dir| dir.join(file_name))
}

fn read_bounded_cache(file_name: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let path = cache_file_path(file_name)?;
    let bytes = std::fs::read(path).ok()?;
    if bytes.is_empty() || bytes.len() > max_bytes {
        return None;
    }
    Some(bytes)
}

fn write_cache_file(file_name: &str, bytes: &[u8]) {
    let Some(path) = cache_file_path(file_name) else {
        return;
    };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, bytes);
}

async fn fetch_bounded_json(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let resp = http::send_logged(
        http::LogCategory::Cache,
        BOT_HTTP_CLIENT
            .get(url)
            .header("Accept", "application/json"),
    )
    .await
    .map_err(|e| format!("Bot command request failed: {e}"))?;

    if !resp.status().is_success() {
        return Err(format!("Bot command request returned {}", resp.status()));
    }
    if let Some(len) = resp.content_length()
        && len as usize > max_bytes
    {
        return Err(format!("Bot command payload too large ({len} bytes)"));
    }
    let bytes = resp
        .bytes()
        .await
        .map_err(|e| format!("Bot command body read failed: {e}"))?;
    if bytes.is_empty() || bytes.len() > max_bytes {
        return Err("Bot command payload size out of bounds".to_string());
    }
    Ok(bytes.to_vec())
}

fn clean_text(raw: &str, max_len: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_len));
    let mut prev_space = false;
    for ch in raw.trim().chars() {
        if out.len() >= max_len {
            break;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out
}

fn valid_command_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && !name.chars().any(char::is_whitespace)
}

// ---------------------------------------------------------------------------
// PotatBotat
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct PotatHelpPayload {
    #[serde(default)]
    data: Vec<PotatHelpCommand>,
}

#[derive(Deserialize)]
struct PotatHelpCommand {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    usage: String,
    #[serde(default)]
    aliases: Vec<String>,
    #[serde(rename = "isDisabled", default)]
    is_disabled: bool,
}

fn parse_potat_catalog(bytes: &[u8]) -> Vec<BotCommandEntry> {
    let raw_commands: Vec<PotatHelpCommand> = serde_json::from_slice::<PotatHelpPayload>(bytes)
        .map(|p| p.data)
        .or_else(|_| serde_json::from_slice::<Vec<PotatHelpCommand>>(bytes))
        .unwrap_or_default();

    let mut out = Vec::with_capacity(raw_commands.len());
    let mut seen = HashSet::new();
    for cmd in raw_commands.into_iter().take(1000) {
        if cmd.is_disabled {
            continue;
        }
        let name = cmd.name.trim();
        if !valid_command_name(name) || !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        let desc = if !cmd.usage.trim().is_empty() {
            clean_text(&cmd.usage, 180)
        } else {
            clean_text(&cmd.description, 180)
        };
        out.push(BotCommandEntry {
            prefix: "#".to_string(),
            name: name.to_string(),
            description: desc,
            is_alias: false,
            is_user_alias: false,
        });
        for alias in cmd.aliases.into_iter().take(16) {
            let alias = alias.trim();
            if !valid_command_name(alias) || !seen.insert(alias.to_ascii_lowercase()) {
                continue;
            }
            out.push(BotCommandEntry {
                prefix: "#".to_string(),
                name: alias.to_string(),
                description: format!("Alias for #{name}"),
                is_alias: true,
                is_user_alias: false,
            });
        }
    }
    out.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    out
}

fn parse_potat_channel(bytes: &[u8]) -> Option<(bool, Vec<String>, Vec<BotCommandEntry>)> {
    let root: serde_json::Value = serde_json::from_slice(bytes).ok()?;
    let data = root.get("data").and_then(|v| {
        if v.is_array() {
            v.as_array()?.first()
        } else {
            Some(v)
        }
    })?;
    let channel_obj = data.get("channel").unwrap_or(data);
    let state_str = channel_obj
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("");
    let joined =
        !state_str.eq_ignore_ascii_case("PARTED") && !state_str.eq_ignore_ascii_case("DISABLED");

    let mut prefixes = Vec::new();
    if let Some(prefix_val) = channel_obj.get("settings").and_then(|s| s.get("prefix")) {
        if let Some(s) = prefix_val.as_str() {
            let trimmed = s.trim();
            if !trimmed.is_empty() && trimmed.len() <= 8 {
                prefixes.push(trimmed.to_string());
            }
        } else if let Some(arr) = prefix_val.as_array() {
            for item in arr {
                if let Some(s) = item.as_str() {
                    let trimmed = s.trim();
                    if !trimmed.is_empty() && trimmed.len() <= 8 {
                        prefixes.push(trimmed.to_string());
                    }
                }
            }
        }
    }
    if prefixes.is_empty() {
        prefixes.push("#".to_string());
    }

    let primary_prefix = prefixes[0].clone();
    let mut commands = Vec::new();
    if let Some(arr) = channel_obj.get("commands").and_then(|v| v.as_array()) {
        for item in arr.iter().take(500) {
            let Some(name) = item
                .get("name")
                .or_else(|| item.get("trigger"))
                .and_then(|v| v.as_str())
                .map(str::trim)
            else {
                continue;
            };
            if !valid_command_name(name) {
                continue;
            }
            let prefix = item
                .get("prefix")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|p| !p.is_empty())
                .unwrap_or(primary_prefix.as_str())
                .to_string();
            let desc = item
                .get("reply")
                .or_else(|| item.get("description"))
                .and_then(|v| v.as_str())
                .map(|s| clean_text(s, 160))
                .unwrap_or_else(|| "Channel Potat command".to_string());
            commands.push(BotCommandEntry {
                prefix,
                name: name.to_string(),
                description: desc,
                is_alias: false,
                is_user_alias: false,
            });
        }
    }
    Some((joined, prefixes, commands))
}

pub fn ensure_potat_loaded(channel_login: &str) {
    let login = channel_login
        .trim()
        .trim_start_matches('#')
        .to_ascii_lowercase();
    let (need_catalog, need_channel) = {
        let Ok(mut store) = STORE.lock() else {
            return;
        };
        if !store.potat_meta.cache_checked {
            store.potat_meta.cache_checked = true;
            if let Some(bytes) = read_bounded_cache("potat-command-catalog.json", MAX_CATALOG_BYTES)
            {
                let parsed = parse_potat_catalog(&bytes);
                if !parsed.is_empty() {
                    store.potat_commands = parsed;
                }
            }
        }
        let need_catalog = store.potat_meta.should_fetch();
        if need_catalog {
            store.potat_meta.in_flight = true;
        }

        let need_channel =
            if !login.is_empty() && login.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                let entry = store.potat_channels.entry(login.clone()).or_default();
                let should = entry.meta.should_fetch();
                if should {
                    entry.meta.in_flight = true;
                }
                should
            } else {
                false
            };
        (need_catalog, need_channel)
    };

    if need_catalog {
        crate::backend::bridge::get_runtime().spawn(async move {
            let result = fetch_bounded_json(POTAT_CATALOG_URL, MAX_CATALOG_BYTES).await;
            if let Ok(mut store) = STORE.lock() {
                store.potat_meta.in_flight = false;
                match result {
                    Ok(bytes) => {
                        let parsed = parse_potat_catalog(&bytes);
                        if !parsed.is_empty() {
                            write_cache_file("potat-command-catalog.json", &bytes);
                            store.potat_commands = parsed;
                            store.potat_meta.last_fetched = Some(Instant::now());
                            store.potat_meta.last_failed = None;
                        } else {
                            store.potat_meta.last_failed = Some(Instant::now());
                        }
                    }
                    Err(err) => {
                        crate::log_cache!(debug, "Potat catalog fetch failed: {err}");
                        store.potat_meta.last_failed = Some(Instant::now());
                    }
                }
            }
        });
    }

    if need_channel {
        let login_owned = login;
        crate::backend::bridge::get_runtime().spawn(async move {
            let url = format!("{POTAT_USER_URL_PREFIX}{login_owned}");
            let result = fetch_bounded_json(&url, MAX_CATALOG_BYTES).await;
            if let Ok(mut store) = STORE.lock() {
                let entry = store.potat_channels.entry(login_owned).or_default();
                entry.meta.in_flight = false;
                match result.ok().and_then(|bytes| parse_potat_channel(&bytes)) {
                    Some((joined, prefixes, commands)) => {
                        entry.joined = joined;
                        entry.prefixes = prefixes;
                        entry.commands = commands;
                        entry.meta.last_fetched = Some(Instant::now());
                        entry.meta.last_failed = None;
                    }
                    None => {
                        entry.meta.last_failed = Some(Instant::now());
                    }
                }
            }
        });
    }
}

pub fn potat_commands_for_channel(
    channel_login: &str,
    include_aliases: bool,
) -> Vec<BotCommandEntry> {
    let login = channel_login
        .trim()
        .trim_start_matches('#')
        .to_ascii_lowercase();
    let Ok(store) = STORE.lock() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut prefix = "#".to_string();
    if let Some(ch) = store.potat_channels.get(&login) {
        if let Some(first_prefix) = ch.prefixes.first() {
            prefix = first_prefix.clone();
        }
        out.extend(ch.commands.iter().cloned());
    }
    for cmd in &store.potat_commands {
        if cmd.is_alias && !include_aliases {
            continue;
        }
        let mut entry = cmd.clone();
        entry.prefix = prefix.clone();
        out.push(entry);
    }
    out
}

// ---------------------------------------------------------------------------
// Supibot
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct SupibotEnvelope<T> {
    #[serde(rename = "statusCode", default)]
    status_code: Option<u16>,
    #[serde(default)]
    data: Vec<T>,
}

#[derive(Default, Deserialize)]
struct SupibotCommandRaw {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    aliases: Vec<String>,
}

#[derive(Default, Deserialize)]
struct SupibotChannelRaw {
    #[serde(default)]
    name: String,
}

#[derive(Default, Deserialize)]
struct SupibotAliasRaw {
    #[serde(default)]
    name: String,
    #[serde(default)]
    invocation: String,
}

fn parse_supibot_commands(bytes: &[u8]) -> Vec<BotCommandEntry> {
    let Ok(env) = serde_json::from_slice::<SupibotEnvelope<SupibotCommandRaw>>(bytes) else {
        return Vec::new();
    };
    if env.status_code.is_some_and(|code| code != 200) {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(env.data.len());
    let mut seen = HashSet::new();
    for cmd in env.data.into_iter().take(2000) {
        let name = cmd.name.trim();
        if !valid_command_name(name) || !seen.insert(name.to_ascii_lowercase()) {
            continue;
        }
        let desc = clean_text(&cmd.description, 180);
        out.push(BotCommandEntry {
            prefix: "$".to_string(),
            name: name.to_string(),
            description: desc,
            is_alias: false,
            is_user_alias: false,
        });
        for alias in cmd.aliases.into_iter().take(16) {
            let alias = alias.trim();
            if !valid_command_name(alias) || !seen.insert(alias.to_ascii_lowercase()) {
                continue;
            }
            out.push(BotCommandEntry {
                prefix: "$".to_string(),
                name: alias.to_string(),
                description: format!("Alias for ${name}"),
                is_alias: true,
                is_user_alias: false,
            });
        }
    }
    out.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    out
}

fn parse_supibot_channels(bytes: &[u8]) -> HashSet<String> {
    let Ok(env) = serde_json::from_slice::<SupibotEnvelope<SupibotChannelRaw>>(bytes) else {
        return HashSet::new();
    };
    if env.status_code.is_some_and(|code| code != 200) {
        return HashSet::new();
    }
    env.data
        .into_iter()
        .take(20_000)
        .filter_map(|c| {
            let name = c.name.trim().to_ascii_lowercase();
            (!name.is_empty()).then_some(name)
        })
        .collect()
}

fn parse_supibot_user_aliases(bytes: &[u8]) -> Vec<BotCommandEntry> {
    let Ok(env) = serde_json::from_slice::<SupibotEnvelope<SupibotAliasRaw>>(bytes) else {
        return Vec::new();
    };
    if env.status_code.is_some_and(|code| code != 200) {
        return Vec::new();
    }
    let mut out = Vec::new();
    for alias in env.data.into_iter().take(1000) {
        let name = alias.name.trim();
        if !valid_command_name(name) {
            continue;
        }
        let desc = if alias.invocation.trim().is_empty() {
            "Supibot user alias".to_string()
        } else {
            clean_text(&alias.invocation, 160)
        };
        out.push(BotCommandEntry {
            prefix: "$$".to_string(),
            name: name.to_string(),
            description: desc,
            is_alias: false,
            is_user_alias: true,
        });
    }
    out.sort_by(|a, b| {
        a.name
            .to_ascii_lowercase()
            .cmp(&b.name.to_ascii_lowercase())
    });
    out
}

pub fn ensure_supibot_loaded() {
    let current_login = crate::backend::settings::get_username()
        .map(|u| u.trim().to_ascii_lowercase())
        .filter(|u| !u.is_empty() && u.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'));

    let (need_commands, need_channels, alias_login_to_fetch) = {
        let Ok(mut store) = STORE.lock() else {
            return;
        };
        if !store.supibot_meta.cache_checked {
            store.supibot_meta.cache_checked = true;
            if let Some(bytes) =
                read_bounded_cache("supibot-command-catalog.json", MAX_CATALOG_BYTES)
            {
                let parsed = parse_supibot_commands(&bytes);
                if !parsed.is_empty() {
                    store.supibot_commands = parsed;
                }
            }
        }
        let need_commands = store.supibot_meta.should_fetch();
        if need_commands {
            store.supibot_meta.in_flight = true;
        }

        if !store.supibot_channels_meta.cache_checked {
            store.supibot_channels_meta.cache_checked = true;
            if let Some(bytes) = read_bounded_cache("supibot-channels.json", MAX_CHANNELS_BYTES) {
                let parsed = parse_supibot_channels(&bytes);
                if !parsed.is_empty() {
                    store.supibot_channels = parsed;
                }
            }
        }
        let need_channels = store.supibot_channels_meta.should_fetch();
        if need_channels {
            store.supibot_channels_meta.in_flight = true;
        }

        let alias_login = match current_login {
            Some(login) => {
                if store.supibot_aliases_login != login {
                    store.supibot_aliases_login = login.clone();
                    store.supibot_user_aliases.clear();
                    store.supibot_aliases_meta = FetchMeta::default();
                }
                if store.supibot_aliases_meta.should_fetch() {
                    store.supibot_aliases_meta.in_flight = true;
                    Some(login)
                } else {
                    None
                }
            }
            None => None,
        };

        (need_commands, need_channels, alias_login)
    };

    if need_commands {
        crate::backend::bridge::get_runtime().spawn(async move {
            let result = fetch_bounded_json(SUPIBOT_COMMANDS_URL, MAX_CATALOG_BYTES).await;
            if let Ok(mut store) = STORE.lock() {
                store.supibot_meta.in_flight = false;
                match result {
                    Ok(bytes) => {
                        let parsed = parse_supibot_commands(&bytes);
                        if !parsed.is_empty() {
                            write_cache_file("supibot-command-catalog.json", &bytes);
                            store.supibot_commands = parsed;
                            store.supibot_meta.last_fetched = Some(Instant::now());
                            store.supibot_meta.last_failed = None;
                        } else {
                            store.supibot_meta.last_failed = Some(Instant::now());
                        }
                    }
                    Err(err) => {
                        crate::log_cache!(debug, "Supibot commands fetch failed: {err}");
                        store.supibot_meta.last_failed = Some(Instant::now());
                    }
                }
            }
        });
    }

    if need_channels {
        crate::backend::bridge::get_runtime().spawn(async move {
            let result = fetch_bounded_json(SUPIBOT_CHANNELS_URL, MAX_CHANNELS_BYTES).await;
            if let Ok(mut store) = STORE.lock() {
                store.supibot_channels_meta.in_flight = false;
                match result {
                    Ok(bytes) => {
                        let parsed = parse_supibot_channels(&bytes);
                        if !parsed.is_empty() {
                            write_cache_file("supibot-channels.json", &bytes);
                            store.supibot_channels = parsed;
                            store.supibot_channels_meta.last_fetched = Some(Instant::now());
                            store.supibot_channels_meta.last_failed = None;
                        } else {
                            store.supibot_channels_meta.last_failed = Some(Instant::now());
                        }
                    }
                    Err(err) => {
                        crate::log_cache!(debug, "Supibot channels fetch failed: {err}");
                        store.supibot_channels_meta.last_failed = Some(Instant::now());
                    }
                }
            }
        });
    }

    if let Some(login) = alias_login_to_fetch {
        crate::backend::bridge::get_runtime().spawn(async move {
            let url = format!("{SUPIBOT_USER_ALIAS_PREFIX}{login}/alias/list/");
            let result = fetch_bounded_json(&url, MAX_CATALOG_BYTES).await;
            if let Ok(mut store) = STORE.lock() {
                store.supibot_aliases_meta.in_flight = false;
                if store.supibot_aliases_login != login {
                    return;
                }
                match result {
                    Ok(bytes) => {
                        store.supibot_user_aliases = parse_supibot_user_aliases(&bytes);
                        store.supibot_aliases_meta.last_fetched = Some(Instant::now());
                        store.supibot_aliases_meta.last_failed = None;
                    }
                    Err(err) => {
                        crate::log_cache!(debug, "Supibot user aliases fetch failed: {err}");
                        store.supibot_aliases_meta.last_failed = Some(Instant::now());
                    }
                }
            }
        });
    }
}

pub fn supibot_commands_for_channel(
    channel_login: &str,
    user_alias_mode: bool,
    include_aliases: bool,
) -> Vec<BotCommandEntry> {
    let login = channel_login
        .trim()
        .trim_start_matches('#')
        .to_ascii_lowercase();
    let Ok(store) = STORE.lock() else {
        return Vec::new();
    };
    // If channel list is loaded and this channel is not in Supibot's active Twitch channels,
    // still allow suggestions if channels list hasn't loaded yet, otherwise gate by channel.
    if !store.supibot_channels.is_empty()
        && !login.is_empty()
        && !store.supibot_channels.contains(&login)
    {
        return Vec::new();
    }
    if user_alias_mode {
        return store.supibot_user_aliases.clone();
    }
    store
        .supibot_commands
        .iter()
        .filter(|cmd| !cmd.is_alias || include_aliases)
        .cloned()
        .collect()
}
