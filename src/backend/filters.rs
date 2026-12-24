//! Filter store for message filtering with expression rules.
//!
//! The evaluator supports boolean operators, typed literals, lists,
//! comparisons, string/list operators, regex literals, regex capture groups,
//! and left-to-right math.

use super::lock_utils::RwLockExt;
pub use echo_core::filter_expression::{
    CostlyVariables, FilterContext as TestContext, FilterExpression,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::sync::{Arc, RwLock};

/// Filter action to take when a rule matches
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FilterAction {
    Allow,
    Hide,
    #[default]
    Highlight,
    /// Replace-matched-text mode. The boolean evaluator does not act on this
    /// variant; ignore-phrase replacements run in a dedicated pass at message
    /// build time (see `backend::filters_replace`). It exists here only so the
    /// action set stays total across the settings <-> evaluator boundary.
    Replace,
}

impl From<crate::backend::settings::FilterAction> for FilterAction {
    fn from(action: crate::backend::settings::FilterAction) -> Self {
        match action {
            crate::backend::settings::FilterAction::Allow => Self::Allow,
            crate::backend::settings::FilterAction::Hide => Self::Hide,
            crate::backend::settings::FilterAction::Highlight => Self::Highlight,
            crate::backend::settings::FilterAction::Replace => Self::Replace,
        }
    }
}

/// A single filter rule
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FilterRule {
    pub id: String,
    pub expression: String,
    pub action: FilterAction,
    pub enabled: bool,
}

impl From<crate::backend::settings::FilterRule> for FilterRule {
    fn from(rule: crate::backend::settings::FilterRule) -> Self {
        Self {
            id: rule.id,
            expression: rule.expression,
            action: rule.action.into(),
            enabled: rule.enabled,
        }
    }
}

/// Result of testing a filter against a message
#[derive(Debug, Clone)]
pub struct FilterTestResult {
    pub matched: bool,
    pub action: FilterAction,
    pub matched_text: Option<String>,
}

/// A rule `test_message` evaluates: an enabled, non-empty rule other than
/// Replace, with its compiled expression (`None` when it does not parse; such
/// a rule still yields an unmatched result).
type CompiledRule = (FilterAction, Option<Arc<FilterExpression>>);

#[derive(Debug, Default)]
struct CompiledRules {
    rules: Vec<CompiledRule>,
    /// What any of `rules` reads.
    costly_variables: CostlyVariables,
}

#[derive(Debug, Default)]
struct FilterState {
    filters: Vec<FilterRule>,
    compiled: HashMap<String, Result<FilterExpression, String>>,
    /// The rules `test_message` evaluates and the
    /// `settings::filters_version()` they were built from.
    rules: Option<(u64, Arc<CompiledRules>)>,
}

/// Filter store manager.
///
/// Settings owns persisted filter CRUD. This store owns parser/evaluator cache
/// and falls back to its local vector only for tests or direct future callers.
pub struct FilterStore {
    state: RwLock<FilterState>,
}

impl FilterStore {
    fn new() -> Self {
        Self {
            state: RwLock::new(FilterState::default()),
        }
    }

    /// Get the filters that apply to every channel from persisted settings.
    pub fn filters(&self) -> Vec<FilterRule> {
        let persisted: Vec<FilterRule> = crate::backend::settings::get_filters()
            .into_iter()
            .filter(|filter| !filter.split_only)
            .map(Into::into)
            .collect();

        if persisted.is_empty() {
            self.state.read_or_recover().filters.clone()
        } else {
            persisted
        }
    }

    /// Whether any enabled non-Replace filter rules are currently configured.
    #[inline]
    pub fn has_enabled_rules(&self) -> bool {
        !self.compiled_rules().rules.is_empty()
    }

    /// Whether any enabled filter highlights messages.
    pub fn has_enabled_highlight_rules(&self) -> bool {
        self.compiled_rules()
            .rules
            .iter()
            .any(|(action, _)| *action == FilterAction::Highlight)
    }

    /// The costly variables any enabled rule reads.
    pub fn costly_variables(&self) -> CostlyVariables {
        self.compiled_rules().costly_variables
    }

    /// Test a message against all enabled filters.
    pub fn test_message(&self, ctx: &TestContext) -> Vec<FilterTestResult> {
        evaluate_rules(&self.compiled_rules().rules, ctx)
    }

    /// Test a message of which only the variables `known` accepts are filled
    /// in. A Hide or Highlight rule that reads any other does not match. An
    /// Allow rule that does might have matched, so evaluation ends there and no
    /// later rule can hide the message.
    pub fn test_message_knowing(
        &self,
        ctx: &TestContext,
        known: impl Fn(&str) -> bool,
    ) -> Vec<FilterTestResult> {
        evaluate_known_rules(&self.compiled_rules().rules, ctx, &known)
    }

    /// The rules to evaluate, compiled once per filter-set version instead
    /// of cloning every rule and expression for each message. Shared
    /// expressions also keep their regexes' match caches warm.
    fn compiled_rules(&self) -> Arc<CompiledRules> {
        let version = crate::backend::settings::filters_version();
        if let Some((built, rules)) = &self.state.read_or_recover().rules
            && *built == version
        {
            return Arc::clone(rules);
        }
        let rules = Arc::new(self.compile_rules(self.filters()));
        self.state.write_or_recover().rules = Some((version, Arc::clone(&rules)));
        rules
    }

    /// The enabled, non-empty, non-Replace rules of `filters`, in order,
    /// each with its compiled expression or none when it does not parse.
    fn compile_rules(&self, filters: Vec<FilterRule>) -> CompiledRules {
        let rules: Vec<CompiledRule> = filters
            .into_iter()
            .filter(|filter| {
                filter.enabled
                    && !filter.expression.trim().is_empty()
                    && filter.action != FilterAction::Replace
            })
            .map(|filter| {
                let compiled = self.compiled_expression(&filter.expression).ok();
                (filter.action, compiled.map(Arc::new))
            })
            .collect();
        let costly_variables = rules
            .iter()
            .filter_map(|(_, expression)| expression.as_ref())
            .fold(CostlyVariables::default(), |read, expression| {
                read.union(expression.costly_variables())
            });
        CompiledRules {
            rules,
            costly_variables,
        }
    }

    fn compiled_expression(&self, expr: &str) -> Result<FilterExpression, String> {
        let key = expr.trim().to_string();

        if let Some(cached) = self.state.read_or_recover().compiled.get(&key).cloned() {
            return cached;
        }

        let parsed = FilterExpression::parse(&key);
        self.state
            .write_or_recover()
            .compiled
            .insert(key, parsed.clone());
        parsed
    }

    pub fn validate_expression(&self, expr: &str) -> Result<(), String> {
        self.compiled_expression(expr).map(|_| ())
    }
}

/// One result per rule: a rule whose expression did not parse, or failed to
/// evaluate, is unmatched but keeps its action.
fn evaluate_rules(rules: &[CompiledRule], ctx: &TestContext) -> Vec<FilterTestResult> {
    rules.iter().map(|rule| evaluate_rule(rule, ctx)).collect()
}

fn evaluate_rule((action, expression): &CompiledRule, ctx: &TestContext) -> FilterTestResult {
    let evaluation = expression
        .as_ref()
        .and_then(|expression| expression.evaluate(ctx).ok());
    FilterTestResult {
        matched: evaluation.as_ref().is_some_and(|e| e.matched),
        action: *action,
        matched_text: evaluation.and_then(|e| e.matched_text),
    }
}

/// See [`FilterStore::test_message_knowing`].
fn evaluate_known_rules(
    rules: &[CompiledRule],
    ctx: &TestContext,
    known: &dyn Fn(&str) -> bool,
) -> Vec<FilterTestResult> {
    let mut results = Vec::with_capacity(rules.len());
    for rule in rules {
        let (action, expression) = rule;
        if expression
            .as_ref()
            .is_some_and(|expression| !expression.reads_only(known))
        {
            if *action == FilterAction::Allow {
                break;
            }
            continue;
        }
        results.push(evaluate_rule(rule, ctx));
    }
    results
}

pub fn validate_filter_expression(expr: &str) -> Result<(), String> {
    let trimmed = expr.trim();
    if trimmed.is_empty() {
        return Err("Filter expression is required".to_string());
    }
    FILTER_STORE.validate_expression(trimmed)
}

/// Global filter store instance
pub static FILTER_STORE: LazyLock<FilterStore> = LazyLock::new(FilterStore::new);

#[cfg(test)]
mod tests {
    use super::*;
    use core::prelude::v1::test;

    fn rule(id: &str, expression: &str, action: FilterAction, enabled: bool) -> FilterRule {
        FilterRule {
            id: id.to_string(),
            expression: expression.to_string(),
            action,
            enabled,
        }
    }

    #[test]
    fn a_rule_that_does_not_parse_yields_an_unmatched_result_with_its_action() {
        let store = FilterStore::new();
        let rules = store
            .compile_rules(vec![
                rule(
                    "broken",
                    "message.content contains (",
                    FilterAction::Hide,
                    true,
                ),
                rule(
                    "disabled",
                    r#"message.content contains "hi""#,
                    FilterAction::Hide,
                    false,
                ),
                rule("blank", "   ", FilterAction::Hide, true),
                rule("replace", "hi", FilterAction::Replace, true),
                rule(
                    "match",
                    r#"message.content contains "hi""#,
                    FilterAction::Highlight,
                    true,
                ),
            ])
            .rules;
        assert!(rules[0].1.is_none(), "the broken rule does not parse");
        let ctx = TestContext {
            content: "hi chat".to_string(),
            ..Default::default()
        };
        let results = evaluate_rules(&rules, &ctx);
        let summary: Vec<(bool, FilterAction)> = results
            .iter()
            .map(|result| (result.matched, result.action))
            .collect();
        assert_eq!(
            summary,
            vec![(false, FilterAction::Hide), (true, FilterAction::Highlight)]
        );
        assert!(results[0].matched_text.is_none());
    }

    #[test]
    fn a_rule_reading_an_unknown_variable_never_hides() {
        let store = FilterStore::new();
        let ctx = TestContext {
            content: "hi chat".to_string(),
            ..Default::default()
        };
        let hides = |rules: &[(&str, FilterAction)]| {
            let rules = rules
                .iter()
                .map(|(expression, action)| rule(expression, expression, *action, true))
                .collect();
            crate::backend::highlight_decision::fold_privmsg_filter_results(&evaluate_known_rules(
                &store.compile_rules(rules).rules,
                &ctx,
                &|name| name == "message.content",
            ))
            .hide
        };
        let hi = (r#"message.content contains "hi""#, FilterAction::Hide);
        assert!(hides(&[hi]));
        // The message was not filled in as a subscriber's, but might be one's.
        assert!(!hides(&[("author.sub_length < 3", FilterAction::Hide)]));
        assert!(hides(&[("author.sub_length < 3", FilterAction::Hide), hi]));
        // An Allow rule that might have matched keeps the message.
        assert!(!hides(&[("author.subbed", FilterAction::Allow), hi]));
        assert!(!hides(&[
            (r#"message.content contains "chat""#, FilterAction::Allow),
            hi
        ]));
        assert!(hides(&[hi, ("author.subbed", FilterAction::Allow)]));
    }

    #[test]
    fn only_enabled_rules_ask_for_costly_variables() {
        let store = FilterStore::new();
        let highlighted = |enabled| {
            rule(
                "highlighted",
                "!flags.highlighted",
                FilterAction::Hide,
                enabled,
            )
        };
        let plain = rule("plain", "author.subbed", FilterAction::Hide, true);
        assert!(
            store
                .compile_rules(vec![plain.clone(), highlighted(true)])
                .costly_variables
                .highlighted
        );
        assert_eq!(
            store
                .compile_rules(vec![plain, highlighted(false)])
                .costly_variables,
            CostlyVariables::default()
        );
    }
}
