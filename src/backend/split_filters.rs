//! Filters attached to single splits.
//!
//! A split filter is a saved [`FilterRule`] with `split_only` set. Channel
//! filters run once, when a message arrives, and what they hide is hidden from
//! every split. A split filter runs against the rows a channel holds, for the
//! splits it is attached to, and those show only the rows all their filters
//! match. The rows themselves are never changed, so other splits of the same
//! channel keep every one of them.

use super::filters::CostlyVariables;
use super::lock_utils::MutexExt;
use super::settings::{self, FilterRule};
use echo_core::filter_expression::FilterExpression;
use echo_core::message::ChatMessage;
use rustc_hash::FxHashMap;
use std::cell::RefCell;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};

/// The filters attached to one split, compiled.
#[derive(Debug, Default)]
pub struct SplitFilter {
    labels: Vec<String>,
    expressions: Vec<FilterExpression>,
    costly_variables: CostlyVariables,
}

impl SplitFilter {
    /// `None` when no attached rule can be used, so the split shows everything
    /// rather than nothing.
    pub(crate) fn from_rules<'a>(rules: impl Iterator<Item = &'a FilterRule>) -> Option<Self> {
        let mut filter = Self::default();
        for rule in rules {
            let Ok(expression) = compile(&rule.expression) else {
                continue;
            };
            filter.costly_variables = filter.costly_variables.union(expression.costly_variables());
            filter.expressions.push(expression);
            filter.labels.push(rule.label().to_string());
        }
        (!filter.expressions.is_empty()).then_some(filter)
    }

    /// Whether every attached filter matches the row. The signed-in account's
    /// messages always show while the user exempts them from filters.
    pub fn shows(&self, message: &ChatMessage) -> bool {
        if settings::get_exclude_user_messages_from_filter()
            && settings::is_signed_in_username(&message.sender)
        {
            return true;
        }
        let context = super::irc::row_filter_context(message, self.costly_variables);
        self.expressions.iter().all(|expression| {
            expression
                .evaluate(&context)
                .is_ok_and(|evaluation| evaluation.matched)
        })
    }

    /// Names of the attached filters, in list order.
    pub fn labels(&self) -> &[String] {
        &self.labels
    }

    /// Whether the answer for a row can change when badges load.
    pub fn reads_external_badges(&self) -> bool {
        self.costly_variables.external_badges
    }
}

/// The compiled filters of every set of ids asked for since the filters last
/// changed, with the `settings::filters_version()` they belong to.
#[derive(Default)]
struct Resolved {
    version: u64,
    filters: FxHashMap<Vec<String>, Option<Arc<SplitFilter>>>,
}

/// The filter for a split with `ids` attached. `None` when nothing is attached
/// or none of it can be used. The same filter is returned until the saved
/// filters change.
pub fn resolve(ids: &[String]) -> Option<Arc<SplitFilter>> {
    static RESOLVED: LazyLock<Mutex<Resolved>> = LazyLock::new(Mutex::default);
    if ids.is_empty() {
        return None;
    }
    let version = settings::filters_version();
    let mut resolved = RESOLVED.lock_or_recover();
    if resolved.version != version {
        *resolved = Resolved {
            version,
            ..Resolved::default()
        };
    }
    if let Some(filter) = resolved.filters.get(ids) {
        return filter.clone();
    }
    let rules = settings::get_split_filters();
    let filter =
        SplitFilter::from_rules(rules.iter().filter(|rule| ids.contains(&rule.id))).map(Arc::new);
    resolved.filters.insert(ids.to_vec(), filter.clone());
    filter
}

/// Whether any split filter is saved. Reads one atomic unless the filters
/// changed since the last call.
pub fn any_saved() -> bool {
    /// `filters_version() << 1`, plus whether there was one.
    static SEEN: AtomicU64 = AtomicU64::new(0);
    let version = settings::filters_version();
    let seen = SEEN.load(Ordering::Acquire);
    if seen >> 1 == version {
        return seen & 1 == 1;
    }
    let any = !settings::get_split_filters().is_empty();
    SEEN.store(version << 1 | u64::from(any), Ordering::Release);
    any
}

/// Why `expression` cannot be a split filter, if it cannot.
pub fn validate(expression: &str) -> Result<(), String> {
    let expression = expression.trim();
    if expression.is_empty() {
        return Err("Filter expression is required".to_string());
    }
    compile(expression).map(|_| ())
}

fn compile(expression: &str) -> Result<FilterExpression, String> {
    let compiled = FilterExpression::parse(expression.trim())?;
    let unknown = RefCell::new(None);
    if compiled.reads_only(&|name| {
        let kept = row_keeps_variable(name);
        if !kept {
            unknown.borrow_mut().get_or_insert_with(|| name.to_string());
        }
        kept
    }) {
        return Ok(compiled);
    }
    let name = unknown.into_inner().unwrap_or_default();
    Err(format!(
        "{name} is only known while a message arrives, so a split filter can't use it"
    ))
}

/// Whether a chat row still answers a filter variable. Moderation and event
/// details and a reward's title and cost are only in the event itself.
fn row_keeps_variable(name: &str) -> bool {
    !(name.starts_with("moderator.")
        || name.starts_with("moderation.")
        || name.starts_with("target.")
        || name.starts_with("event.")
        || matches!(
            name,
            "reason"
                | "source"
                | "status"
                | "reward.title"
                | "reward.name"
                | "reward.cost"
                | "reward.points"
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;
    use echo_core::message::{HighlightType, MessageFlags};

    fn rule(name: &str, expression: &str) -> FilterRule {
        FilterRule::for_splits(name.to_string(), name, expression.to_string())
    }

    fn filter(expressions: &[&str]) -> Option<SplitFilter> {
        let rules: Vec<FilterRule> = expressions
            .iter()
            .map(|expression| rule(expression, expression))
            .collect();
        SplitFilter::from_rules(rules.iter())
    }

    fn message(sender: &str, badges: &[&str], content: &str) -> ChatMessage {
        ChatMessage {
            channel: "alpha".into(),
            sender: sender.into(),
            content: content.into(),
            badges: badges.iter().map(|badge| Arc::from(*badge)).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn a_split_shows_what_every_attached_filter_matches() {
        let both = filter(&[
            r#"author.badges contains "moderator""#,
            r#"message.content contains "ban""#,
        ])
        .expect("two filters");
        assert!(both.shows(&message("mod", &["moderator/1"], "ban him")));
        assert!(!both.shows(&message("mod", &["moderator/1"], "hello")));
        assert!(!both.shows(&message("viewer", &["subscriber/6"], "ban him")));
        assert_eq!(both.labels().len(), 2);
    }

    #[test]
    fn a_filter_that_cannot_run_is_left_out() {
        assert!(filter(&["author.subbed &&"]).is_none());
        assert!(filter(&[r#"event.action == "ban""#]).is_none());
        let rest = filter(&["author.subbed &&", "author.subbed"]).expect("one filter");
        assert!(rest.shows(&message("viewer", &["founder/0"], "hi")));
        assert!(!rest.shows(&message("viewer", &[], "hi")));
    }

    #[test]
    fn system_rows_and_highlights_can_be_selected() {
        let mut row = message("System", &[], "alice has been banned.");
        row.flags = MessageFlags {
            is_system: true,
            ..Default::default()
        };
        assert!(filter(&["flags.system"]).unwrap().shows(&row));
        assert!(!filter(&["!flags.system"]).unwrap().shows(&row));

        let highlighted = filter(&["flags.highlighted"]).unwrap();
        let mut row = message("viewer", &[], "hi");
        row.flags.highlight_type = Some(HighlightType::FirstMessage);
        assert!(!highlighted.shows(&row), "not a mention or a rule");
        row.flags.filter_facts.is_highlighted = true;
        assert!(highlighted.shows(&row), "behind another highlight");
        row.flags.filter_facts.is_highlighted = false;
        row.flags.highlight_type = Some(HighlightType::Mention);
        assert!(highlighted.shows(&row));
    }

    #[test]
    fn validation_names_the_variable_a_row_does_not_keep() {
        assert_eq!(validate("author.subbed && bits.amount > 100"), Ok(()));
        let error = validate("author.subbed && reward.title == \"Hydrate\"").unwrap_err();
        assert!(error.starts_with("reward.title "), "{error}");
        assert!(validate("  ").is_err());
        assert!(validate("author.subbed &&").is_err());
    }
}
