//! Offline preflight of an org's policies for the TVC app lifecycle: can this
//! user, approving alone, run each step? Turnkey has no dry-run, so this
//! mirrors its rules: the root quorum bypasses policies, a matching deny wins
//! over any allow, and nothing is allowed without a matching allow.
//!
//! Only the expression shapes these orgs use are understood. Anything else
//! makes the verdict `Unknown`, never a guess.

use std::fmt;

/// A step of the app lifecycle and the activity behind it.
pub struct Step {
    pub activity: &'static str,
    pub name: &'static str,
    /// Optional steps are reported but don't fail the check.
    pub required: bool,
}

/// Every activity a user needs to create, deploy, run and tear down an app.
/// `tvc app create` registers new operators inside the app activity; a
/// separate operator activity is only `tvc operator create` (hosted/YubiKey).
pub const LIFECYCLE: &[Step] = &[
    step("ACTIVITY_TYPE_CREATE_TVC_APP", "create app", true),
    step(
        "ACTIVITY_TYPE_CREATE_TVC_OPERATOR",
        "create operator",
        false,
    ),
    step(
        "ACTIVITY_TYPE_CREATE_TVC_DEPLOYMENT",
        "create deployment",
        true,
    ),
    step(
        "ACTIVITY_TYPE_CREATE_TVC_MANIFEST_APPROVALS",
        "approve manifest",
        true,
    ),
    step(
        "ACTIVITY_TYPE_UPDATE_TVC_APP_LIVE_DEPLOYMENT",
        "set live",
        true,
    ),
    step(
        "ACTIVITY_TYPE_DELETE_TVC_DEPLOYMENT",
        "delete deployment",
        true,
    ),
    step(
        "ACTIVITY_TYPE_RESTORE_TVC_DEPLOYMENT",
        "restore deployment",
        true,
    ),
    step(
        "ACTIVITY_TYPE_DELETE_TVC_APP_AND_DEPLOYMENTS",
        "delete app",
        true,
    ),
];

const fn step(activity: &'static str, name: &'static str, required: bool) -> Step {
    Step {
        activity,
        name,
        required,
    }
}

pub struct Rule {
    pub name: String,
    pub allow: bool,
    pub condition: Option<String>,
    pub consensus: Option<String>,
}

pub struct Subject<'a> {
    pub user_id: &'a str,
    pub tags: &'a [String],
}

pub struct RootQuorum<'a> {
    pub threshold: i32,
    pub user_ids: &'a [String],
}

#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Root quorum of one: policies don't apply.
    Root,
    /// Allowed by these policies.
    Allowed(Vec<String>),
    /// A matching deny policy.
    Denied(String),
    /// No matching allow. `root_threshold` is set when the user is in a
    /// larger root quorum, which can still approve with others.
    NotAllowed { root_threshold: Option<i32> },
    /// These policies use expressions this checker can't evaluate.
    Unknown(Vec<String>),
}

impl Verdict {
    pub fn ok(&self) -> bool {
        matches!(self, Self::Root | Self::Allowed(_))
    }
}

impl fmt::Display for Verdict {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Root => write!(f, "OK       root quorum (policies bypassed)"),
            Self::Allowed(names) => write!(f, "OK       allowed by: {}", names.join("; ")),
            Self::Denied(name) => write!(f, "DENIED   by: {name}"),
            Self::NotAllowed {
                root_threshold: Some(t),
            } => write!(
                f,
                "MISSING  no allow policy; root quorum needs {t} approvals"
            ),
            Self::NotAllowed {
                root_threshold: None,
            } => write!(f, "MISSING  no allow policy matches"),
            Self::Unknown(names) => {
                write!(f, "UNKNOWN  can't evaluate: {}", names.join("; "))
            }
        }
    }
}

/// The verdict for `subject` running `activity_type` with no other approver.
pub fn evaluate(
    activity_type: &str,
    subject: &Subject<'_>,
    root: &RootQuorum<'_>,
    rules: &[Rule],
) -> Verdict {
    let in_root = root.user_ids.iter().any(|id| id == subject.user_id);
    if in_root && root.threshold <= 1 {
        return Verdict::Root;
    }
    let mut allowed = Vec::new();
    let mut unknown = Vec::new();
    for rule in rules {
        match applies(rule, activity_type, subject) {
            Some(true) if !rule.allow => return Verdict::Denied(rule.name.clone()),
            Some(true) => allowed.push(rule.name.clone()),
            Some(false) => {}
            None => unknown.push(rule.name.clone()),
        }
    }
    // An unreadable allow only matters if nothing readable allows; an
    // unreadable deny always might.
    let unknown_deny = rules.iter().any(|r| !r.allow && unknown.contains(&r.name));
    if unknown_deny || (allowed.is_empty() && !unknown.is_empty()) {
        return Verdict::Unknown(unknown);
    }
    if allowed.is_empty() {
        return Verdict::NotAllowed {
            root_threshold: in_root.then_some(root.threshold),
        };
    }
    Verdict::Allowed(allowed)
}

/// Whether `rule` matches this activity and approver; `None` if unreadable.
fn applies(rule: &Rule, activity_type: &str, subject: &Subject<'_>) -> Option<bool> {
    let condition = match rule.condition.as_deref() {
        None | Some("") => true,
        Some(expr) => any_of(expr, |term| condition_term(term, activity_type))?,
    };
    if !condition {
        return Some(false);
    }
    any_of(rule.consensus.as_deref()?, |term| {
        consensus_term(term, subject)
    })
}

/// Evaluate `a || b || ...`, each term by `term`. Any `&&`, or a term `term`
/// can't read, makes the whole expression unreadable.
fn any_of(expr: &str, term: impl Fn(&str) -> Option<bool>) -> Option<bool> {
    let expr = strip_parens(expr.trim());
    if expr.contains("&&") {
        return None;
    }
    let mut result = false;
    for part in expr.split("||") {
        result |= term(strip_parens(part.trim()))?;
    }
    Some(result)
}

fn condition_term(term: &str, activity_type: &str) -> Option<bool> {
    match term {
        "true" => Some(true),
        "false" => Some(false),
        _ => {
            let rest = term.strip_prefix("activity.type")?.trim_start();
            let value = quoted(rest.strip_prefix("==")?.trim())?;
            Some(value == activity_type)
        }
    }
}

fn consensus_term(term: &str, subject: &Subject<'_>) -> Option<bool> {
    let body = term
        .strip_prefix("approvers.any(")?
        .strip_suffix(')')?
        .trim();
    let (var, pred) = body.split_once(',')?;
    let var = var.trim();
    let pred = pred.trim();
    let field = pred.strip_prefix(var)?.strip_prefix('.')?;
    if let Some(arg) = field
        .strip_prefix("tags.contains(")
        .and_then(|a| a.strip_suffix(')'))
    {
        let tag = quoted(arg.trim())?;
        return Some(subject.tags.iter().any(|t| t == tag));
    }
    let id = quoted(field.strip_prefix("id")?.trim().strip_prefix("==")?.trim())?;
    Some(id == subject.user_id)
}

/// `'x'` or `"x"` -> `x`.
fn quoted(s: &str) -> Option<&str> {
    ['\'', '"']
        .iter()
        .find_map(|&q| s.strip_prefix(q)?.strip_suffix(q))
        .filter(|inner| !inner.contains(['\'', '"']))
}

/// Drop parentheses wrapping the whole expression.
fn strip_parens(mut s: &str) -> &str {
    while let Some(inner) = s.strip_prefix('(').and_then(|r| r.strip_suffix(')')) {
        let mut depth = 0i32;
        let balanced = inner.chars().all(|c| {
            depth += match c {
                '(' => 1,
                ')' => -1,
                _ => 0,
            };
            depth >= 0
        });
        if !balanced || depth != 0 {
            break;
        }
        s = inner.trim();
    }
    s
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]
mod tests {
    use super::*;

    const CREATE_APP: &str = "ACTIVITY_TYPE_CREATE_TVC_APP";
    const DEPLOY: &str = "ACTIVITY_TYPE_CREATE_TVC_DEPLOYMENT";

    fn rule(name: &str, allow: bool, condition: &str, consensus: &str) -> Rule {
        Rule {
            name: name.into(),
            allow,
            condition: Some(condition.into()),
            consensus: Some(consensus.into()),
        }
    }

    fn tagged(tag: &str) -> String {
        format!("approvers.any(user, user.tags.contains('{tag}'))")
    }

    fn verdict(
        activity: &str,
        tags: &[&str],
        root: &[&str],
        threshold: i32,
        rules: &[Rule],
    ) -> Verdict {
        let tags: Vec<String> = tags.iter().map(|t| (*t).to_string()).collect();
        let root_ids: Vec<String> = root.iter().map(|r| (*r).to_string()).collect();
        evaluate(
            activity,
            &Subject {
                user_id: "pepe",
                tags: &tags,
            },
            &RootQuorum {
                threshold,
                user_ids: &root_ids,
            },
            rules,
        )
    }

    #[test]
    fn root_quorum_of_one_bypasses_policies() {
        let deny = rule("deny all", false, "true", &tagged("t"));
        assert_eq!(
            verdict(CREATE_APP, &["t"], &["pepe"], 1, &[deny]),
            Verdict::Root
        );
    }

    #[test]
    fn larger_root_quorum_still_needs_a_policy() {
        assert_eq!(
            verdict(CREATE_APP, &[], &["pepe", "root"], 2, &[]),
            Verdict::NotAllowed {
                root_threshold: Some(2)
            }
        );
    }

    #[test]
    fn tag_policy_allows_only_its_activities_and_tag() {
        let rules = [rule(
            "app-managers",
            true,
            "activity.type == 'ACTIVITY_TYPE_CREATE_TVC_APP' || activity.type == 'ACTIVITY_TYPE_DELETE_TVC_APP_AND_DEPLOYMENTS'",
            &tagged("app-managers"),
        )];
        assert_eq!(
            verdict(CREATE_APP, &["app-managers"], &[], 1, &rules),
            Verdict::Allowed(vec!["app-managers".into()])
        );
        assert!(!verdict(DEPLOY, &["app-managers"], &[], 1, &rules).ok());
        assert!(!verdict(CREATE_APP, &["releaser"], &[], 1, &rules).ok());
    }

    #[test]
    fn user_id_consensus_and_parens_are_read() {
        let rules = [rule(
            "pepe only",
            true,
            "(activity.type == \"ACTIVITY_TYPE_CREATE_TVC_APP\")",
            "approvers.any(user, user.id == 'pepe')",
        )];
        assert!(verdict(CREATE_APP, &[], &[], 1, &rules).ok());
    }

    #[test]
    fn matching_deny_wins_over_allow() {
        let rules = [
            rule("allow", true, "true", &tagged("t")),
            rule("readonly", false, "true", &tagged("t")),
        ];
        assert_eq!(
            verdict(CREATE_APP, &["t"], &[], 1, &rules),
            Verdict::Denied("readonly".into())
        );
    }

    #[test]
    fn unreadable_expressions_are_unknown_not_guessed() {
        let and = rule("and", true, "activity.type == 'X' && true", &tagged("t"));
        assert_eq!(
            verdict(CREATE_APP, &["t"], &[], 1, &[and]),
            Verdict::Unknown(vec!["and".into()])
        );
        // An unreadable deny can't be ruled out even when an allow matches.
        let rules = [
            rule("allow", true, "true", &tagged("t")),
            rule("odd deny", false, "activity.resource == 'X'", &tagged("t")),
        ];
        assert!(matches!(
            verdict(CREATE_APP, &["t"], &[], 1, &rules),
            Verdict::Unknown(_)
        ));
        // A missing consensus is unreadable too.
        let no_consensus = Rule {
            name: "no consensus".into(),
            allow: true,
            condition: None,
            consensus: None,
        };
        assert!(matches!(
            verdict(CREATE_APP, &[], &[], 1, &[no_consensus]),
            Verdict::Unknown(_)
        ));
    }

    #[test]
    fn readable_allow_wins_over_unreadable_allow() {
        let rules = [
            rule("allow", true, "true", &tagged("t")),
            rule("odd allow", true, "activity.resource == 'X'", &tagged("t")),
        ];
        assert_eq!(
            verdict(CREATE_APP, &["t"], &[], 1, &rules),
            Verdict::Allowed(vec!["allow".into()])
        );
    }

    #[test]
    fn quoted_rejects_mismatched_or_embedded_quotes() {
        assert_eq!(quoted("'a'"), Some("a"));
        assert_eq!(quoted("\"a\""), Some("a"));
        assert_eq!(quoted("'a\""), None);
        assert_eq!(quoted("'a' || 'b'"), None);
    }
}
