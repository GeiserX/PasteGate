use regex::Regex;
use serde::Deserialize;

use crate::{
    config::Policy,
    item::{Direction, Fact, Item, Kind},
};

/// A rule as written in the file.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RawRule {
    direction: Option<Direction>,
    kind: Option<Kind>,
    app: Option<String>,
    min_bytes: Option<u64>,
    max_bytes: Option<u64>,
    pattern: Option<String>,
    policy: Policy,
}

/// A rule that passed validation. All conditions must hold for it to match.
#[derive(Debug, Clone)]
pub(crate) struct Rule {
    raw: RawRule,
    pattern: Option<Regex>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Match {
    Yes,
    No,
    /// Everything known fits, but this fact is missing.
    Needs(Fact),
}

impl RawRule {
    /// A rule that can never match is an error: the user would believe that it
    /// protects something.
    pub(crate) fn check(self) -> Result<Rule, String> {
        let has_condition = self.direction.is_some()
            || self.kind.is_some()
            || self.app.is_some()
            || self.min_bytes.is_some()
            || self.max_bytes.is_some()
            || self.pattern.is_some();
        if !has_condition {
            return Err("has no condition; set the default policy instead".into());
        }
        if self.app.is_some() && self.direction != Some(Direction::Outgoing) {
            return Err("`app` needs `direction = \"outgoing\"`: the source app of an incoming copy is not known".into());
        }
        if self.app.as_deref().is_some_and(|app| app.trim().is_empty()) {
            return Err("`app` is empty".into());
        }
        if let (Some(min), Some(max)) = (self.min_bytes, self.max_bytes)
            && min > max
        {
            return Err("`min_bytes` is larger than `max_bytes`".into());
        }
        if self.pattern.is_some() && self.kind.is_some_and(|kind| !has_text(kind)) {
            return Err("`pattern` works only with `kind` \"text\" or \"link\"".into());
        }
        let pattern = self
            .pattern
            .as_deref()
            .map(Regex::new)
            .transpose()
            .map_err(|error| format!("`pattern` is not valid: {error}"))?;
        Ok(Rule { raw: self, pattern })
    }
}

impl Rule {
    pub(crate) fn policy(&self) -> Policy {
        self.raw.policy
    }

    /// Whether the rule can ever match a copy in this direction.
    pub(crate) fn concerns(&self, direction: Direction) -> bool {
        self.raw.direction.is_none_or(|wanted| wanted == direction)
    }

    /// Whether both rules do the same to a copy in a direction that both concern.
    pub(crate) fn decides_like(&self, other: &Self) -> bool {
        let conditions = |rule: &Self| RawRule {
            direction: None,
            ..rule.raw.clone()
        };
        conditions(self) == conditions(other)
    }

    /// One condition that is known to fail settles it, whatever is missing.
    pub(crate) fn matches(&self, direction: Direction, item: &Item) -> Match {
        if !self.concerns(direction) {
            return Match::No;
        }
        let conditions = [
            self.raw
                .kind
                .map(|wanted| known(item.kind, Fact::Kind, |kind| kind == wanted)),
            (self.raw.min_bytes.is_some() || self.raw.max_bytes.is_some()).then(|| {
                known(item.size, Fact::Size, |size| {
                    self.raw.min_bytes.is_none_or(|min| size >= min)
                        && self.raw.max_bytes.is_none_or(|max| size <= max)
                })
            }),
            self.pattern
                .as_ref()
                .map(|pattern| match (item.kind, &item.text) {
                    (Some(kind), _) if !has_text(kind) => Match::No,
                    (_, None) => Match::Needs(Fact::Text),
                    (_, Some(text)) if !pattern.is_match(text.as_str()) => Match::No,
                    // An image can come with a text too, so the text alone does
                    // not show that this is a text.
                    (None, _) => Match::Needs(Fact::Kind),
                    (Some(_), _) => Match::Yes,
                }),
            // Bundle ids do not depend on case.
            self.raw.app.as_ref().map(|wanted| {
                known(item.app.as_ref(), Fact::App, |app| {
                    app.as_str().eq_ignore_ascii_case(wanted)
                })
            }),
        ];
        let mut result = Match::Yes;
        for condition in conditions.into_iter().flatten() {
            match condition {
                Match::No => return Match::No,
                Match::Needs(_) if result == Match::Yes => result = condition,
                Match::Needs(_) | Match::Yes => {}
            }
        }
        result
    }
}

fn has_text(kind: Kind) -> bool {
    matches!(kind, Kind::Text | Kind::Link)
}

fn known<T>(value: Option<T>, fact: Fact, test: impl FnOnce(T) -> bool) -> Match {
    match value {
        None => Match::Needs(fact),
        Some(value) => {
            if test(value) {
                Match::Yes
            } else {
                Match::No
            }
        }
    }
}
