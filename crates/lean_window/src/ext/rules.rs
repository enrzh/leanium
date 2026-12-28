//! Rules of `declarativeNetRequest`, as lines of a filter list: the blocker of the browser can
//! refuse requests and make exceptions, and that is all that there is here. A rule that wants more,
//! or that would come to mean something else, is not taken.

use super::json::Json;

/// Rules in the files of an extension, and those that it brings while it runs.
pub const MAX_RULES: usize = 30_000;
/// The latter.
pub const MAX_OWN: usize = 5_000;
/// Expanded filter text per extension, including priority suffixes.
pub(crate) const MAX_FILTER: usize = 8 << 20;
/// Domains in one rule.
const MAX_DOMAINS: usize = 1_000;

/// A rule that can be used.
#[derive(Clone, Debug, PartialEq)]
pub struct Rule {
    /// Its number.
    pub id: u64,
    priority: f64,
    allows: bool,
    lines: Vec<String>,
}

const KINDS: [(&str, &str); 11] = [
    ("sub_frame", "subdocument"),
    ("stylesheet", "stylesheet"),
    ("script", "script"),
    ("image", "image"),
    ("font", "font"),
    ("object", "object"),
    ("xmlhttprequest", "xmlhttprequest"),
    ("ping", "ping"),
    ("media", "media"),
    ("websocket", "websocket"),
    ("other", "other"),
];

/// What the browser never refuses, or does not make: rules may name it, for nothing.
const NEVER: [&str; 4] = ["main_frame", "csp_report", "webtransport", "webbundle"];

fn domains(of: &Json, name: &str) -> Result<Vec<String>, String> {
    let all = of.texts(name);
    let is_domain = |d: &String| !d.is_empty() && d.len() < 254 && d.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-'));
    if all.len() > MAX_DOMAINS || !all.iter().all(is_domain) {
        return Err(format!("{name} has something that is no domain, or too many"));
    }
    Ok(all)
}

impl Rule {
    /// Reads a rule.
    ///
    /// # Errors
    ///
    /// Says why it cannot be used.
    pub fn parse(rule: &Json) -> Result<Rule, String> {
        let mut room = MAX_FILTER;
        Self::parse_with_budget(rule, &mut room)
    }

    pub(crate) fn parse_with_budget(rule: &Json, room: &mut usize) -> Result<Rule, String> {
        let id = rule.get("id").and_then(Json::number).filter(|n| *n >= 1.0 && n.fract() == 0.0 && *n < 1e15).ok_or("a rule needs an id of 1 or more")? as u64;
        let wrong = |why: &str| format!("Rule with id {id}: {why}");
        let action = rule.get("action").and_then(|a| a.get("type")).and_then(Json::text).unwrap_or_default();
        let (start, whole) = match action {
            "block" => ("", false),
            "allow" => ("@@", false),
            "allowAllRequests" => ("@@", true),
            _ => return Err(wrong(&format!("the action {action:?} is not there"))),
        };
        let none = Json::Object(Vec::new());
        let when = rule.get("condition").unwrap_or(&none);
        for name in ["regexFilter", "excludedRequestDomains", "requestMethods", "excludedRequestMethods", "tabIds", "excludedTabIds", "responseHeaders", "excludedResponseHeaders"] {
            if when.get(name).is_some() {
                return Err(wrong(&format!("the condition {name} is not there")));
            }
        }
        let mut options = Vec::new();
        let kind = |name: &String| KINDS.iter().find(|k| k.0 == name).map(|k| k.1);
        let (on, off) = (when.texts("resourceTypes"), when.texts("excludedResourceTypes"));
        if let Some(odd) = on.iter().chain(&off).find(|n| kind(n).is_none() && !NEVER.contains(&n.as_str())) {
            return Err(wrong(&format!("there is no resource type {odd:?}")));
        }
        if whole {
            // It is for the page at the top and all that this asks for.
            if on.iter().any(|n| n != "main_frame") || on.is_empty() {
                return Err(wrong("allowAllRequests is there for main_frame only"));
            }
            options.push("document".to_owned());
        } else {
            options.extend(on.iter().filter_map(kind).map(str::to_owned));
            if options.is_empty() && !on.is_empty() {
                return Err(wrong("what the user opens himself is not refused"));
            }
            options.extend(off.iter().filter_map(kind).map(|k| format!("~{k}")));
        }
        match when.get("domainType").and_then(Json::text) {
            None => {}
            Some("thirdParty") => options.push("third-party".into()),
            Some("firstParty") => options.push("first-party".into()),
            Some(_) => return Err(wrong("there is no such domainType")),
        }
        if when.get("isUrlFilterCaseSensitive").is_some_and(Json::is_true) {
            options.push("match-case".into());
        }
        let (by, not_by) = (domains(when, "initiatorDomains")?, domains(when, "excludedInitiatorDomains")?);
        let by: Vec<String> = by.into_iter().chain(not_by.into_iter().map(|d| format!("~{d}"))).collect();
        if !by.is_empty() {
            options.push(format!("domain={}", by.join("|")));
        }
        let to = domains(when, "requestDomains")?;
        let filter = when.get("urlFilter").and_then(Json::text);
        let patterns: Vec<String> = match (filter, to.is_empty()) {
            (Some(_), false) => return Err(wrong("urlFilter and requestDomains are not there together")),
            (None, false) => to.iter().map(|d| format!("||{d}^")).collect(),
            (filter, true) => {
                let filter = filter.unwrap_or("*");
                // It must not become something else in a list: an exception, a note, a rule that hides.
                let is_plain = filter.bytes().all(|b| b.is_ascii_graphic()) && !filter.starts_with(['!', '[', '@']) && !["##", "#@", "#?", "#$", "#%"].iter().any(|m| filter.contains(m));
                if filter.is_empty() || filter.len() > 1000 || !is_plain {
                    return Err(wrong("this urlFilter cannot be used"));
                }
                // With slashes around it, it would be a regular expression.
                vec![if filter.len() > 1 && filter.starts_with('/') && filter.ends_with('/') { format!("{filter}*") } else { filter.to_owned() }]
            }
        };
        // Always with a sign for the options, as the filter may have one.
        if options.is_empty() {
            options.push("all".into());
        }
        let options = options.join(",");
        let overhead = start.len() + options.len() + "$,important\n".len();
        let size = patterns.iter().fold(0usize, |n, p| n.saturating_add(p.len() + overhead));
        *room = room.checked_sub(size).ok_or_else(|| wrong("the expanded filter list is too long"))?;
        let lines = patterns.into_iter().map(|p| format!("{start}{p}${options}")).collect();
        let priority = rule.get("priority").and_then(Json::number).unwrap_or(1.0);
        Ok(Rule { id, priority, allows: action != "block", lines })
    }
}

/// All rules as one list. An exception wins over a rule to refuse of the same or a lower priority.
pub fn list(all: &[Rule]) -> String {
    let most = all.iter().filter(|r| r.allows).map(|r| r.priority).fold(f64::MIN, f64::max);
    let mut out = String::new();
    for rule in all {
        for line in &rule.lines {
            out.push_str(line);
            out.push_str(if !rule.allows && most > f64::MIN && rule.priority > most { ",important\n" } else { "\n" });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(action: &str, more: &str) -> Result<Rule, String> {
        Rule::parse(&Json::parse(&format!(r#"{{"id":1,"action":{{"type":"{action}"}}{more}}}"#)).unwrap())
    }

    #[test]
    fn rules_become_lines() {
        for (action, when, line) in [
            ("block", r#"{"urlFilter":"||ads.test^"}"#, "||ads.test^$all"),
            ("allow", r#"{"urlFilter":"a$b","resourceTypes":["script","main_frame"],"domainType":"thirdParty"}"#, "@@a$b$script,third-party"),
            ("block", r#"{"requestDomains":["a.test","b.test"],"initiatorDomains":["c.test"],"excludedInitiatorDomains":["d.c.test"]}"#, "||a.test^$domain=c.test|~d.c.test\n||b.test^$domain=c.test|~d.c.test"),
            ("block", r#"{"urlFilter":"/ads/","excludedResourceTypes":["image"],"isUrlFilterCaseSensitive":true}"#, "/ads/*$~image,match-case"),
            ("allowAllRequests", r#"{"urlFilter":"||a.test^","resourceTypes":["main_frame"]}"#, "@@||a.test^$document"),
        ] {
            assert_eq!(list(&[rule(action, &format!(r#","condition":{when}"#)).unwrap()]).trim_end(), line);
        }
        let (high, low) = (rule("block", r#","priority":3,"condition":{"urlFilter":"high"}"#).unwrap(), rule("block", r#","priority":2,"condition":{"urlFilter":"low"}"#).unwrap());
        let allow = rule("allow", r#","priority":2,"condition":{"urlFilter":"x"}"#).unwrap();
        assert_eq!(list(&[high, low, allow]), "high$all,important\nlow$all\n@@x$all\n");
    }

    #[test]
    fn what_cannot_be_done_is_not_taken() {
        for (action, when) in [
            ("redirect", "{}"),
            ("modifyHeaders", "{}"),
            ("block", r#"{"regexFilter":"a"}"#),
            ("block", r###"{"urlFilter":"a.test##div"}"###),
            ("block", r#"{"urlFilter":"@@a"}"#),
            ("block", r#"{"urlFilter":"a\nb"}"#),
            ("block", r#"{"resourceTypes":["main_frame"]}"#),
            ("block", r#"{"resourceTypes":["script,important"]}"#),
            ("block", r#"{"initiatorDomains":["a.test|b"]}"#),
            ("block", r#"{"requestMethods":["post"],"urlFilter":"a"}"#),
        ] {
            assert!(rule(action, &format!(r#","condition":{when}"#)).is_err(), "{action} {when}");
        }
    }
}

#[test]
fn expansion_is_charged_before_building_the_lines() {
    let rule = Json::parse(r#"{"id":1,"action":{"type":"block"},"condition":{"requestDomains":["a.test","b.test"],"initiatorDomains":["c.test"]}}"#).unwrap();
    let mut room = 100;
    assert!(Rule::parse_with_budget(&rule, &mut room).is_ok());
    assert!(Rule::parse_with_budget(&rule, &mut room).is_err());
    let domains = vec!["\"long.example\""; 1000].join(",");
    let big = format!(r#"{{"id":1,"action":{{"type":"block"}},"condition":{{"requestDomains":[{domains}],"initiatorDomains":[{domains}]}}}}"#);
    assert!(Rule::parse(&Json::parse(&big).unwrap()).is_err());
}
