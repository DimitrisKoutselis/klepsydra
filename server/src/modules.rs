//! Which parts of Klepsydra run, from KLEPSYDRA_MODULES: a comma list of module names, "all" (the default), and
//! "-name" to leave one out (e.g. "all,-ui" for the API without the web UI). A module that is off has no routes and
//! no menu entry, and ClickHouse is not contacted at all when no module needs it.
//! Sign-in, users, projects and API keys are always on: every module needs them.

use std::sync::LazyLock;

pub const NAMES: [&str; 12] = [
    "traces", "sessions", "logs", "prompts", "datasets", "experiments", "playground", "review", "dashboards", "alerts", "transfer", "ui",
];

#[derive(Debug)]
pub struct Modules(Vec<&'static str>);

pub static M: LazyLock<Modules> = LazyLock::new(|| {
    let raw = std::env::var("KLEPSYDRA_MODULES").unwrap_or_default();
    let m = Modules::parse(if raw.trim().is_empty() { "all" } else { &raw }).unwrap_or_else(|e| panic!("KLEPSYDRA_MODULES: {e}"));
    // the older single switch still works
    let dash_off = matches!(std::env::var("KLEPSYDRA_DASHBOARDS").unwrap_or_default().to_ascii_lowercase().as_str(), "false" | "0" | "off" | "no");
    if dash_off { Modules(m.0.into_iter().filter(|n| *n != "dashboards").collect()) } else { m }
});

impl Modules {
    pub fn parse(spec: &str) -> Result<Self, String> {
        let mut on: Vec<&'static str> = Vec::new();
        for part in spec.split(',').map(|s| s.trim().to_ascii_lowercase()).filter(|s| !s.is_empty()) {
            let (off, name) = match part.strip_prefix('-') { Some(n) => (true, n.to_string()), None => (false, part) };
            let names: Vec<&'static str> = if name == "all" { NAMES.to_vec() } else {
                vec![*NAMES.iter().find(|n| **n == name).ok_or_else(|| format!("unknown module {name:?}; known: all, {}", NAMES.join(", ")))?]
            };
            if off { on.retain(|n| !names.contains(n)) } else { names.into_iter().for_each(|n| if !on.contains(&n) { on.push(n) }) }
        }
        let m = Modules(on);
        if m.on("experiments") && !m.on("datasets") {
            return Err("experiments runs over datasets: add datasets".into());
        }
        if m.on("dashboards") && !(m.spans() || m.on("logs")) {
            return Err("dashboards show traces or logs: add traces, sessions or logs".into());
        }
        if m.on("alerts") && !(m.spans() || m.on("logs")) {
            return Err("alerts watch traces or logs: add traces, sessions or logs".into());
        }
        if m.on("review") && !m.on("traces") {
            return Err("review shows traces to score: add traces".into());
        }
        Ok(m)
    }

    pub fn on(&self, name: &str) -> bool {
        self.0.contains(&name)
    }

    /// In NAMES order, for /auth/config and the UI.
    pub fn list(&self) -> Vec<&'static str> {
        NAMES.iter().copied().filter(|n| self.on(n)).collect()
    }

    /// Spans are written (POST /v1/ingest) when anything reads them; experiments trace their runs.
    pub fn spans(&self) -> bool {
        self.on("traces") || self.on("sessions") || self.on("experiments")
    }

    pub fn clickhouse(&self) -> bool {
        self.spans() || self.on("logs") || self.on("dashboards") || self.on("alerts") || self.on("transfer")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lists() {
        assert_eq!(Modules::parse("all").unwrap().list(), NAMES.to_vec());
        assert_eq!(Modules::parse("all,-ui").unwrap().list().len(), 11);
        assert!(Modules::parse("review,prompts").is_err());
        assert!(Modules::parse("alerts,prompts").is_err());
        assert!(Modules::parse("playground").unwrap().list() == ["playground"]);
        let m = Modules::parse(" Sessions , prompts").unwrap();
        assert_eq!(m.list(), ["sessions", "prompts"]);
        assert!(m.spans() && m.clickhouse() && !m.on("traces"));
        let lean = Modules::parse("prompts,datasets,ui").unwrap();
        assert!(!lean.clickhouse());
        assert!(Modules::parse("traces,tracez").unwrap_err().contains("unknown module"));
        assert!(Modules::parse("experiments").is_err());
        assert!(Modules::parse("dashboards,prompts").is_err());
    }
}
