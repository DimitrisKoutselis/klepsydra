//! Masking at intake: sensitive text is replaced before a span or log line is stored, captured as a prompt or sent to
//! the online judge. Off unless configured, so it costs nothing by default.
//!   KLEPSYDRA_MASK           built-in rules, a comma list: email, phone, card, ip, secret (or "all")
//!   KLEPSYDRA_MASK_PATTERNS  your own regular expressions, one per line; matches become [masked]
//! Only string values are masked (JSON keys and numbers stay), so the stored JSON stays valid whatever a pattern matches.

use regex_lite::{Captures, Regex};
use serde_json::Value;
use std::{borrow::Cow, sync::LazyLock};

const BUILT_IN: [(&str, &str); 5] = [
    ("email", r"[A-Za-z0-9._%+-]+@[A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,}"),
    // international numbers only: a leading + keeps ids, prices and timestamps safe
    ("phone", r"\+\d[\d ()-]{6,}\d"),
    // 13 to 19 digits, spaces or dashes between; only numbers that pass the Luhn check are masked
    ("card", r"\b\d(?:[ -]?\d){12,18}\b"),
    ("ip", r"\b(?:\d{1,3}\.){3}\d{1,3}\b"),
    ("secret", r"(?:\bsk-[A-Za-z0-9_-]{16,}|\bak_[0-9a-f]{64}\b|\bAKIA[0-9A-Z]{16}\b|\bgh[pousr]_[A-Za-z0-9]{30,}|\bxox[abprs]-[A-Za-z0-9-]{10,}|\bAIza[0-9A-Za-z_-]{35}|\b[Bb]earer\s+[A-Za-z0-9._~+/-]{16,}=*)"),
];

pub struct Mask(Vec<(Regex, String, bool)>); // pattern, replacement, Luhn check

pub static MASK: LazyLock<Option<Mask>> = LazyLock::new(|| {
    let m = Mask::new(&std::env::var("KLEPSYDRA_MASK").unwrap_or_default(), &std::env::var("KLEPSYDRA_MASK_PATTERNS").unwrap_or_default())
        .unwrap_or_else(|e| panic!("{e}"));
    (!m.0.is_empty()).then_some(m)
});

fn luhn(digits: &str) -> bool {
    let d: Vec<u32> = digits.chars().filter_map(|c| c.to_digit(10)).collect();
    let sum: u32 = d.iter().rev().enumerate().map(|(i, &x)| if i % 2 == 1 { if x * 2 > 9 { x * 2 - 9 } else { x * 2 } } else { x }).sum();
    sum.is_multiple_of(10)
}

impl Mask {
    pub fn new(rules: &str, patterns: &str) -> Result<Self, String> {
        let mut out = Vec::new();
        for r in rules.split(',').map(|r| r.trim().to_ascii_lowercase()).filter(|r| !r.is_empty()) {
            let picked: Vec<_> = BUILT_IN.iter().filter(|(n, _)| r == "all" || *n == r).collect();
            if picked.is_empty() {
                return Err(format!("KLEPSYDRA_MASK: unknown rule {r:?}; known: all, email, phone, card, ip, secret"));
            }
            for (name, re) in picked {
                out.push((Regex::new(re).unwrap(), format!("[{name}]"), *name == "card"));
            }
        }
        for p in patterns.lines().map(str::trim).filter(|p| !p.is_empty()) {
            let re = Regex::new(p).map_err(|e| format!("KLEPSYDRA_MASK_PATTERNS: {p:?}: {e}"))?;
            out.push((re, "[masked]".into(), false));
        }
        Ok(Mask(out))
    }

    pub fn text<'a>(&self, s: &'a str) -> Cow<'a, str> {
        let mut cur = Cow::Borrowed(s);
        for (re, with, check) in &self.0 {
            if !re.is_match(&cur) {
                continue;
            }
            let next = if *check {
                re.replace_all(&cur, |c: &Captures| if luhn(&c[0]) { with.clone() } else { c[0].to_string() }).into_owned()
            } else {
                re.replace_all(&cur, with.as_str()).into_owned()
            };
            cur = Cow::Owned(next);
        }
        cur
    }

    pub fn string(&self, s: &mut String) {
        if let Cow::Owned(m) = self.text(s) {
            *s = m;
        }
    }

    pub fn value(&self, v: &mut Value) {
        match v {
            Value::String(s) => self.string(s),
            Value::Array(a) => a.iter_mut().for_each(|x| self.value(x)),
            Value::Object(o) => o.values_mut().for_each(|x| self.value(x)),
            _ => {}
        }
    }

    pub fn spans(&self, spans: &mut [crate::ch::SpanIn]) {
        for s in spans {
            for v in [&mut s.input, &mut s.output, &mut s.metadata].into_iter().flatten() {
                self.value(v);
            }
            if let Some(e) = &mut s.error {
                self.string(e);
            }
        }
    }
}

/// Masks spans in place when masking is on.
pub fn spans(spans: &mut [crate::ch::SpanIn]) {
    if let Some(m) = &*MASK {
        m.spans(spans);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn masks_built_ins_and_patterns() {
        let m = Mask::new("all", "order-\\d+").unwrap();
        assert_eq!(m.text("mail jo.doe@ex-ample.co.uk now"), "mail [email] now");
        assert_eq!(m.text("call +30 210 123 4567"), "call [phone]");
        assert_eq!(m.text("card 4111 1111 1111 1111 ok"), "card [card] ok");
        assert_eq!(m.text("ts 1734512345678"), "ts 1734512345678"); // 13 digits failing Luhn stay
        assert_eq!(m.text("from 10.0.0.12"), "from [ip]");
        assert_eq!(m.text("key sk-ant-abcdefghijklmnop1234"), "key [secret]");
        assert_eq!(m.text("Authorization: Bearer abcdefghijklmnopqrstuvwxyz"), "Authorization: [secret]");
        assert_eq!(m.text("ref order-991"), "ref [masked]");
        assert!(matches!(m.text("nothing here"), Cow::Borrowed(_)));
        let mut v = json!({ "messages": [{ "content": "I am a@b.io" }], "n": 4111111111111111u64 });
        m.value(&mut v);
        assert_eq!(v, json!({ "messages": [{ "content": "I am [email]" }], "n": 4111111111111111u64 }));
        assert!(Mask::new("emails", "").is_err());
        assert!(Mask::new("", "(").is_err());
    }
}
