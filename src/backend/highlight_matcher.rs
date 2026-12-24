//! Immutable compiled highlight rules for the IRC message ingress path.

use arc_swap::ArcSwap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, LazyLock};

use echo_core::filter_expression::CostlyVariables;

use super::{
    HighlightBlacklistUser, HighlightRule, HighlightRuleEffects, HighlightRuleTarget,
    MatchedHighlightRule,
};

#[derive(Default)]
pub(super) struct CompiledHighlightRules {
    rules: Vec<CompiledHighlightRule>,
    /// The costly variables the filter rules read; `None` without any.
    filter_variables: Option<CostlyVariables>,
}

struct CompiledHighlightRule {
    target: HighlightRuleTarget,
    matcher: HighlightMatcher,
    pattern: String,
    color: Option<String>,
    show_in_mentions: bool,
    play_sound: bool,
    alert: bool,
    sound_path: Option<String>,
}

enum HighlightMatcher {
    Phrase(regex::Regex),
    UserExact {
        pattern: String,
        case_sensitive: bool,
    },
    UserRegex(regex::Regex),
    BadgeExact {
        candidates: Vec<BadgeCandidate>,
        case_sensitive: bool,
    },
    BadgeRegex(regex::Regex),
    Filter(echo_core::filter_expression::FilterExpression),
}

struct BadgeCandidate {
    name: String,
    value: Option<String>,
}

/// The published rule set is immutable. Incoming messages only load one Arc
/// and run prebuilt matchers; edits compile a replacement before publishing it.
static COMPILED_HIGHLIGHT_RULES: LazyLock<ArcSwap<CompiledHighlightRules>> =
    LazyLock::new(|| ArcSwap::from_pointee(CompiledHighlightRules::default()));
static COMPILED_HIGHLIGHT_RULES_PUBLISHED: AtomicBool = AtomicBool::new(false);

pub(super) fn publish(rules: &[HighlightRule]) {
    COMPILED_HIGHLIGHT_RULES.store(Arc::new(CompiledHighlightRules::from_rules(rules)));
    COMPILED_HIGHLIGHT_RULES_PUBLISHED.store(true, Ordering::Release);
}

fn current() -> arc_swap::Guard<Arc<CompiledHighlightRules>> {
    if !COMPILED_HIGHLIGHT_RULES_PUBLISHED.load(Ordering::Acquire) {
        LazyLock::force(&super::SETTINGS);
    }
    COMPILED_HIGHLIGHT_RULES.load()
}

/// The enabled highlight-excluded users, with regex entries prebuilt. An entry
/// whose regex does not compile never matches.
#[derive(Default)]
struct CompiledExcludedUsers {
    exact: Vec<String>,
    regex: Vec<regex::Regex>,
}

static COMPILED_EXCLUDED_USERS: LazyLock<ArcSwap<CompiledExcludedUsers>> =
    LazyLock::new(|| ArcSwap::from_pointee(CompiledExcludedUsers::default()));
static COMPILED_EXCLUDED_USERS_PUBLISHED: AtomicBool = AtomicBool::new(false);

impl CompiledExcludedUsers {
    fn from_users(users: &[HighlightBlacklistUser]) -> Self {
        let mut compiled = Self::default();
        for user in users.iter().filter(|user| user.enabled) {
            let pattern = user.pattern.trim();
            if pattern.is_empty() {
                continue;
            }
            if user.regex {
                compiled.regex.extend(build_regex(pattern, false));
            } else {
                compiled.exact.push(pattern.to_owned());
            }
        }
        compiled
    }

    fn matches_regex(&self, username: &str) -> bool {
        self.regex.iter().any(|regex| regex.is_match(username))
    }

    fn matches(&self, username: &str) -> bool {
        self.exact
            .iter()
            .any(|pattern| username.eq_ignore_ascii_case(pattern))
            || self.matches_regex(username)
    }
}

pub(super) fn publish_excluded_users(users: &[HighlightBlacklistUser]) {
    COMPILED_EXCLUDED_USERS.store(Arc::new(CompiledExcludedUsers::from_users(users)));
    COMPILED_EXCLUDED_USERS_PUBLISHED.store(true, Ordering::Release);
}

pub(super) fn is_excluded_user(username: &str) -> bool {
    if !COMPILED_EXCLUDED_USERS_PUBLISHED.load(Ordering::Acquire) {
        LazyLock::force(&super::SETTINGS);
    }
    COMPILED_EXCLUDED_USERS.load().matches(username)
}

pub(super) fn is_excluded_by_regex(username: &str) -> bool {
    is_excluded_user(username) && COMPILED_EXCLUDED_USERS.load().matches_regex(username)
}

impl CompiledHighlightRules {
    fn from_rules(rules: &[HighlightRule]) -> Self {
        let rules: Vec<CompiledHighlightRule> = rules
            .iter()
            .filter(|rule| rule.enabled)
            .filter_map(CompiledHighlightRule::from_rule)
            .collect();
        let filter_variables = rules
            .iter()
            .filter_map(|rule| match &rule.matcher {
                HighlightMatcher::Filter(expression) => Some(expression.costly_variables()),
                _ => None,
            })
            .reduce(CostlyVariables::union);
        Self {
            rules,
            filter_variables,
        }
    }

    pub(super) fn first_match(
        &self,
        message: &str,
        sender_login: &str,
        badges: &[String],
        targets: &[HighlightRuleTarget],
        is_self_sender: bool,
        filter_ctx: Option<&echo_core::filter_expression::FilterContext>,
    ) -> Option<MatchedHighlightRule> {
        for target in targets {
            for rule in self.rules.iter().filter(|rule| rule.target == *target) {
                if let Some(badge) =
                    rule.matches(message, sender_login, badges, is_self_sender, filter_ctx)
                {
                    return Some(rule.matched_rule(sender_login, badge));
                }
            }
        }
        None
    }

    pub(super) fn effects(
        &self,
        message: &str,
        sender_login: &str,
        badges: &[String],
        targets: &[HighlightRuleTarget],
        is_self_sender: bool,
        filter_ctx: Option<&echo_core::filter_expression::FilterContext>,
    ) -> Option<HighlightRuleEffects> {
        let mut effects = None;
        for target in targets {
            for rule in self.rules.iter().filter(|rule| rule.target == *target) {
                if rule
                    .matches(message, sender_login, badges, is_self_sender, filter_ctx)
                    .is_none()
                {
                    continue;
                }
                let merged = effects.get_or_insert_with(HighlightRuleEffects::default);
                merged.play_sound |= rule.play_sound;
                if rule.play_sound && merged.sound_path.is_none() {
                    merged.sound_path = rule
                        .sound_path
                        .clone()
                        .filter(|path| !path.trim().is_empty());
                }
                merged.alert |= rule.alert;
                merged.show_in_mentions |= rule.show_in_mentions;
            }
        }
        effects
    }
}

impl CompiledHighlightRule {
    fn from_rule(rule: &HighlightRule) -> Option<Self> {
        let pattern = rule.normalized_pattern()?;
        let matcher = match rule.target {
            HighlightRuleTarget::Phrase => compile_phrase(pattern, rule)?,
            HighlightRuleTarget::User => compile_user(pattern, rule)?,
            HighlightRuleTarget::Badge => compile_badge(pattern, rule)?,
            HighlightRuleTarget::Filter => {
                echo_core::filter_expression::FilterExpression::parse(pattern)
                    .ok()
                    .map(HighlightMatcher::Filter)?
            }
        };
        Some(Self {
            target: rule.target,
            matcher,
            pattern: rule.pattern.clone(),
            color: rule.color.clone(),
            show_in_mentions: rule.show_in_mentions,
            play_sound: rule.play_sound,
            alert: rule.alert,
            sound_path: rule.sound_path.clone(),
        })
    }

    fn matches(
        &self,
        message: &str,
        sender_login: &str,
        badges: &[String],
        is_self_sender: bool,
        filter_ctx: Option<&echo_core::filter_expression::FilterContext>,
    ) -> Option<Option<String>> {
        match &self.matcher {
            HighlightMatcher::Phrase(regex) => {
                (!is_self_sender && regex.is_match(message)).then_some(None)
            }
            HighlightMatcher::UserExact {
                pattern,
                case_sensitive,
            } => {
                let matches = if *case_sensitive {
                    sender_login == pattern
                } else {
                    sender_login.eq_ignore_ascii_case(pattern)
                };
                matches.then_some(None)
            }
            HighlightMatcher::UserRegex(regex) => regex.is_match(sender_login).then_some(None),
            HighlightMatcher::BadgeExact {
                candidates,
                case_sensitive,
            } => candidates.iter().find_map(|candidate| {
                badges
                    .iter()
                    .find(|badge| badge_matches(candidate, badge, *case_sensitive))
                    .cloned()
                    .map(Some)
            }),
            HighlightMatcher::BadgeRegex(regex) => badges
                .iter()
                .find(|badge| regex.is_match(badge))
                .cloned()
                .map(Some),
            HighlightMatcher::Filter(expr) => {
                let ctx = filter_ctx?;
                expr.evaluate(ctx)
                    .ok()
                    .is_some_and(|eval| eval.matched)
                    .then_some(None)
            }
        }
    }

    fn matched_rule(&self, sender_login: &str, badge: Option<String>) -> MatchedHighlightRule {
        let highlight_type = match self.target {
            HighlightRuleTarget::Phrase => crate::backend::models::HighlightType::CustomPhrase {
                pattern: self.pattern.clone(),
                color: self.color.clone(),
            },
            HighlightRuleTarget::User => crate::backend::models::HighlightType::CustomUser {
                username: sender_login.to_string(),
                color: self.color.clone(),
            },
            HighlightRuleTarget::Badge => crate::backend::models::HighlightType::CustomBadge {
                badge: badge.expect("badge matcher always returns a badge"),
                color: self.color.clone(),
            },
            HighlightRuleTarget::Filter => crate::backend::models::HighlightType::CustomPhrase {
                pattern: format!("filter:{}", self.pattern),
                color: self.color.clone(),
            },
        };
        MatchedHighlightRule {
            highlight_type,
            show_in_mentions: self.show_in_mentions,
            play_sound: self.play_sound,
            alert: self.alert,
            sound_path: self.sound_path.clone(),
        }
    }
}

fn compile_regex(pattern: &str, rule: &HighlightRule) -> Option<regex::Regex> {
    build_regex(pattern, rule.case_sensitive)
}

fn build_regex(pattern: &str, case_sensitive: bool) -> Option<regex::Regex> {
    regex::RegexBuilder::new(pattern)
        .case_insensitive(!case_sensitive)
        .unicode(true)
        .build()
        .ok()
}

fn compile_phrase(pattern: &str, rule: &HighlightRule) -> Option<HighlightMatcher> {
    if rule.regex {
        return compile_regex(pattern, rule).map(HighlightMatcher::Phrase);
    }
    let boundary_pattern = format!(r"(?:\b|\s|^){}(?:\b|\s|$)", regex::escape(pattern));
    compile_regex(&boundary_pattern, rule).map(HighlightMatcher::Phrase)
}

fn compile_user(pattern: &str, rule: &HighlightRule) -> Option<HighlightMatcher> {
    if rule.regex {
        compile_regex(pattern, rule).map(HighlightMatcher::UserRegex)
    } else {
        Some(HighlightMatcher::UserExact {
            pattern: pattern.to_owned(),
            case_sensitive: rule.case_sensitive,
        })
    }
}

fn compile_badge(pattern: &str, rule: &HighlightRule) -> Option<HighlightMatcher> {
    if rule.regex {
        return compile_regex(pattern, rule).map(HighlightMatcher::BadgeRegex);
    }
    let candidates = pattern
        .split(',')
        .map(str::trim)
        .filter(|candidate| !candidate.is_empty())
        .map(BadgeCandidate::parse)
        .collect::<Vec<_>>();
    (!candidates.is_empty()).then_some(HighlightMatcher::BadgeExact {
        candidates,
        case_sensitive: rule.case_sensitive,
    })
}

impl BadgeCandidate {
    fn parse(candidate: &str) -> Self {
        let (name, value) = split_badge_key_value(candidate);
        Self {
            name: name.to_owned(),
            value: value.map(ToOwned::to_owned),
        }
    }
}

fn badge_matches(candidate: &BadgeCandidate, badge: &str, case_sensitive: bool) -> bool {
    let (badge_name, badge_value) = split_badge_key_value(badge);
    let name_matches = if case_sensitive {
        badge_name == candidate.name
    } else {
        badge_name.eq_ignore_ascii_case(&candidate.name)
    };
    name_matches
        && candidate.value.as_deref().is_none_or(|candidate_value| {
            badge_value.is_some_and(|value| {
                if case_sensitive {
                    value == candidate_value
                } else {
                    value.eq_ignore_ascii_case(candidate_value)
                }
            })
        })
}

fn split_badge_key_value(badge: &str) -> (&str, Option<&str>) {
    badge
        .split_once('/')
        .or_else(|| badge.split_once(':'))
        .map(|(name, value)| (name, Some(value)))
        .unwrap_or((badge, None))
}

/// The published rule set, for a one-off evaluation that must not see a
/// concurrent edit halfway through.
pub(super) fn published() -> Arc<CompiledHighlightRules> {
    Arc::clone(&current())
}

/// Compile `rules` the way a publish does, without publishing them.
pub(super) fn compile(rules: &[HighlightRule]) -> Arc<CompiledHighlightRules> {
    Arc::new(CompiledHighlightRules::from_rules(rules))
}

/// Whether `rule` (enabled or not) would record `origin` on a row it
/// highlights: the same pattern for a phrase rule, or a matcher that accepts
/// the recorded sender or badge for a user or badge rule.
pub(super) fn rule_produces_origin(
    rule: &HighlightRule,
    origin: echo_core::highlight_explanation::HighlightRuleOrigin<'_>,
) -> bool {
    use echo_core::highlight_explanation::HighlightRuleKind;

    match origin.kind {
        HighlightRuleKind::Phrase => {
            if rule.target == HighlightRuleTarget::Filter {
                origin
                    .value
                    .strip_prefix("filter:")
                    .is_some_and(|expr| expr == rule.pattern)
            } else {
                rule.target == HighlightRuleTarget::Phrase && rule.pattern == origin.value
            }
        }
        HighlightRuleKind::User => {
            rule.target == HighlightRuleTarget::User
                && CompiledHighlightRule::from_rule(rule).is_some_and(|compiled| {
                    compiled
                        .matches("", origin.value, &[], false, None)
                        .is_some()
                })
        }
        HighlightRuleKind::Badge => {
            let badges = [origin.value.to_owned()];
            rule.target == HighlightRuleTarget::Badge
                && CompiledHighlightRule::from_rule(rule).is_some_and(|compiled| {
                    compiled.matches("", "", &badges, false, None).is_some()
                })
        }
    }
}

pub(super) fn filter_variables() -> Option<CostlyVariables> {
    current().filter_variables
}

pub(super) fn match_rule_for_targets(
    message: &str,
    sender_login: &str,
    badges: &[String],
    targets: &[HighlightRuleTarget],
    current_user: &str,
    filter_ctx: Option<&echo_core::filter_expression::FilterContext>,
) -> Option<MatchedHighlightRule> {
    let is_self_sender =
        !current_user.is_empty() && sender_login.eq_ignore_ascii_case(current_user);
    current().first_match(
        message,
        sender_login,
        badges,
        targets,
        is_self_sender,
        filter_ctx,
    )
}

pub(super) fn match_effects_for_targets(
    message: &str,
    sender_login: &str,
    badges: &[String],
    targets: &[HighlightRuleTarget],
    current_user: &str,
    filter_ctx: Option<&echo_core::filter_expression::FilterContext>,
) -> Option<HighlightRuleEffects> {
    let is_self_sender =
        !current_user.is_empty() && sender_login.eq_ignore_ascii_case(current_user);
    current().effects(
        message,
        sender_login,
        badges,
        targets,
        is_self_sender,
        filter_ctx,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn rule(target: HighlightRuleTarget, pattern: &str) -> HighlightRule {
        HighlightRule {
            id: pattern.to_owned(),
            target,
            pattern: pattern.to_owned(),
            regex: false,
            case_sensitive: false,
            show_in_mentions: true,
            play_sound: false,
            alert: false,
            sound_path: None,
            enabled: true,
            color: None,
        }
    }

    fn excluded(id: &str, pattern: &str, regex: bool, enabled: bool) -> HighlightBlacklistUser {
        HighlightBlacklistUser {
            id: id.to_owned(),
            pattern: pattern.to_owned(),
            regex,
            enabled,
        }
    }

    #[test]
    fn excluded_users_match_names_and_regexes_and_skip_unusable_entries() {
        let compiled = CompiledExcludedUsers::from_users(&[
            excluded("a", " NightBot ", false, true),
            excluded("b", "^stream.*s$", true, true),
            excluded("c", "disabled", false, false),
            excluded("d", "[", true, true),
            excluded("e", "  ", true, true),
        ]);
        assert!(compiled.matches("nightbot"));
        assert!(compiled.matches("StreamElements"));
        assert!(!compiled.matches("nightbot2"));
        assert!(!compiled.matches("disabled"));
        assert!(!compiled.matches("["));
        assert!(!CompiledExcludedUsers::default().matches("nightbot"));
    }

    #[test]
    fn excluded_user_edits_and_imports_apply_to_the_next_lookup() {
        use crate::backend::settings::{
            ImportedCollections, add_highlight_blacklist_user, append_collections,
            is_highlight_blacklisted_user, remove_highlight_blacklist_user,
            update_highlight_blacklist_user,
        };

        assert!(!is_highlight_blacklisted_user("excl_first"));
        add_highlight_blacklist_user(excluded("excl-1", "excl_first", false, true));
        assert!(is_highlight_blacklisted_user("Excl_First"));

        update_highlight_blacklist_user("excl-1", excluded("", "^excl_sec", true, true));
        assert!(!is_highlight_blacklisted_user("excl_first"));
        assert!(is_highlight_blacklisted_user("excl_second"));

        append_collections(ImportedCollections {
            highlight_blacklist_users: vec![excluded("excl-2", "excl_third", false, true)],
            ..Default::default()
        });
        assert!(is_highlight_blacklisted_user("excl_third"));

        remove_highlight_blacklist_user("excl-1");
        remove_highlight_blacklist_user("excl-2");
        assert!(!is_highlight_blacklisted_user("excl_second"));
        assert!(!is_highlight_blacklisted_user("excl_third"));
        assert!(!is_highlight_blacklisted_user(" "));
    }

    #[test]
    fn ignoring_a_user_by_name_leaves_patterns_and_other_users_alone() {
        use crate::backend::settings::{
            HighlightIgnore, add_highlight_blacklist_user, get_highlight_blacklist_users,
            highlight_ignore, remove_highlight_blacklist_user, set_user_highlights_ignored,
        };

        let entries_for = |name: &str| {
            get_highlight_blacklist_users()
                .into_iter()
                .filter(|user| !user.regex && user.pattern.eq_ignore_ascii_case(name))
                .count()
        };

        assert_eq!(highlight_ignore("ign_first"), HighlightIgnore::Off);
        set_user_highlights_ignored("ign_first", true);
        set_user_highlights_ignored("Ign_First", true);
        assert_eq!(entries_for("ign_first"), 1);
        assert_eq!(highlight_ignore("Ign_First"), HighlightIgnore::ByName);
        set_user_highlights_ignored("IGN_first", false);
        assert_eq!(entries_for("ign_first"), 0);
        assert_eq!(highlight_ignore("ign_first"), HighlightIgnore::Off);

        // A switched-off entry is switched on again, not doubled.
        add_highlight_blacklist_user(excluded("ign-1", "Ign_Second", false, false));
        set_user_highlights_ignored("ign_second", true);
        assert_eq!(entries_for("ign_second"), 1);
        assert_eq!(highlight_ignore("ign_second"), HighlightIgnore::ByName);

        add_highlight_blacklist_user(excluded("ign-2", "^ign_sec", true, true));
        assert_eq!(highlight_ignore("ign_second"), HighlightIgnore::ByPattern);
        set_user_highlights_ignored("ign_second", false);
        assert_eq!(entries_for("ign_second"), 0);
        assert_eq!(highlight_ignore("ign_second"), HighlightIgnore::ByPattern);
        remove_highlight_blacklist_user("ign-2");
        assert_eq!(highlight_ignore("ign_second"), HighlightIgnore::Off);
    }

    #[test]
    fn preserves_target_order_and_phrase_boundary_case_semantics() {
        let mut invalid = rule(HighlightRuleTarget::Phrase, "[");
        invalid.regex = true;
        let phrase = rule(HighlightRuleTarget::Phrase, "needle");
        let user = rule(HighlightRuleTarget::User, "sender");
        let compiled = CompiledHighlightRules::from_rules(&[invalid, phrase, user]);

        let matched = compiled
            .first_match(
                "NEEDLE",
                "sender",
                &[],
                &[HighlightRuleTarget::User, HighlightRuleTarget::Phrase],
                false,
                None,
            )
            .expect("user rule matches first target");
        assert!(matches!(
            matched.highlight_type,
            crate::backend::models::HighlightType::CustomUser { .. }
        ));
        assert!(
            compiled
                .first_match(
                    "NEEDLEX",
                    "other",
                    &[],
                    &[HighlightRuleTarget::Phrase],
                    false,
                    None,
                )
                .is_none()
        );
        assert!(
            compiled
                .first_match(
                    "NEEDLE",
                    "other",
                    &[],
                    &[HighlightRuleTarget::Phrase],
                    false,
                    None,
                )
                .is_some()
        );
    }

    #[test]
    fn preserves_badge_text_and_merges_effects_in_rule_order() {
        let badge = rule(HighlightRuleTarget::Badge, "subscriber/12, vip");
        let mut alert = rule(HighlightRuleTarget::Phrase, "alert");
        alert.alert = true;
        alert.show_in_mentions = false;
        let mut sound = rule(HighlightRuleTarget::Phrase, "alert");
        sound.play_sound = true;
        sound.sound_path = Some("ding.wav".to_owned());
        let compiled = CompiledHighlightRules::from_rules(&[badge, alert, sound]);

        let matched = compiled
            .first_match(
                "ignored",
                "sender",
                &["subscriber/12".to_owned()],
                &[HighlightRuleTarget::Badge],
                false,
                None,
            )
            .expect("badge rule matches");
        assert!(matches!(
            matched.highlight_type,
            crate::backend::models::HighlightType::CustomBadge { ref badge, .. }
                if badge == "subscriber/12"
        ));

        let effects = compiled
            .effects(
                "ALERT",
                "sender",
                &[],
                &[HighlightRuleTarget::Phrase],
                false,
                None,
            )
            .expect("phrase rules match");
        assert!(effects.alert);
        assert!(effects.play_sound);
        assert!(effects.show_in_mentions);
        assert_eq!(effects.sound_path.as_deref(), Some("ding.wav"));
    }

    #[test]
    fn a_rule_without_a_sound_file_leaves_a_later_rules_file() {
        let mut phrase = rule(HighlightRuleTarget::Phrase, "hello");
        phrase.play_sound = true;
        let mut silent = rule(HighlightRuleTarget::User, "friend");
        silent.sound_path = Some("silent.wav".to_owned());
        let mut friend = rule(HighlightRuleTarget::User, "friend");
        friend.play_sound = true;
        friend.sound_path = Some("friend.wav".to_owned());
        let mut later = friend.clone();
        later.sound_path = Some("later.wav".to_owned());

        let effects = |rules: &[HighlightRule]| {
            CompiledHighlightRules::from_rules(rules)
                .effects(
                    "hello",
                    "friend",
                    &[],
                    &[HighlightRuleTarget::Phrase, HighlightRuleTarget::User],
                    false,
                    None,
                )
                .expect("a rule matches")
        };
        let merged = effects(&[phrase.clone(), silent.clone(), friend, later]);
        assert!(merged.play_sound);
        assert_eq!(merged.sound_path.as_deref(), Some("friend.wav"));

        // A file on a rule with Play Sound off is never used.
        let merged = effects(&[phrase, silent]);
        assert!(merged.play_sound);
        assert_eq!(merged.sound_path, None);
    }

    #[test]
    fn filter_rules_report_the_costly_variables_they_read() {
        let compiled = |rules: &[HighlightRule]| CompiledHighlightRules::from_rules(rules);
        let phrase = rule(HighlightRuleTarget::Phrase, "flags.highlighted");
        let plain = rule(HighlightRuleTarget::Filter, "author.subbed");
        let costly = rule(HighlightRuleTarget::Filter, "flags.highlighted");
        assert_eq!(
            compiled(std::slice::from_ref(&phrase)).filter_variables,
            None
        );
        assert_eq!(
            compiled(&[phrase, plain.clone()]).filter_variables,
            Some(CostlyVariables::default())
        );
        assert!(
            compiled(&[plain, costly])
                .filter_variables
                .is_some_and(|read| read.highlighted && !read.external_badges)
        );
    }

    #[test]
    fn rule_origin_matches_the_recorded_pattern_sender_or_badge() {
        use echo_core::highlight_explanation::{HighlightRuleKind, HighlightRuleOrigin};

        let origin = |kind, value| HighlightRuleOrigin {
            kind,
            value,
            color: None,
        };
        let phrase = rule(HighlightRuleTarget::Phrase, "pog");
        assert!(rule_produces_origin(
            &phrase,
            origin(HighlightRuleKind::Phrase, "pog")
        ));
        assert!(!rule_produces_origin(
            &phrase,
            origin(HighlightRuleKind::Phrase, "POG")
        ));
        assert!(!rule_produces_origin(
            &phrase,
            origin(HighlightRuleKind::User, "pog")
        ));

        let mut user = rule(HighlightRuleTarget::User, "^x.*");
        user.regex = true;
        assert!(rule_produces_origin(
            &user,
            origin(HighlightRuleKind::User, "xqc")
        ));
        assert!(!rule_produces_origin(
            &user,
            origin(HighlightRuleKind::User, "forsen")
        ));

        let badge = rule(HighlightRuleTarget::Badge, "subscriber/12, vip");
        assert!(rule_produces_origin(
            &badge,
            origin(HighlightRuleKind::Badge, "vip/1")
        ));
        assert!(!rule_produces_origin(
            &badge,
            origin(HighlightRuleKind::Badge, "subscriber/3")
        ));
    }
}
