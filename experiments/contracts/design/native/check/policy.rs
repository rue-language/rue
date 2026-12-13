//! Report frontend evidence for comparison with the plan, including
//! sites on arms that a given input might never take.
use super::{Bounds, Function, Rel};
use crate::json::{header, quote};

fn list(xs: impl IntoIterator<Item = String>) -> String {
    format!("[{}]", xs.into_iter().collect::<Vec<_>>().join(","))
}

#[derive(Default)]
pub(super) struct Evidence {
    pub calls: Vec<(String, Vec<String>)>,
    pub outputs: Vec<String>,
    obligations: Vec<String>,
}

impl Evidence {
    pub fn range(&mut self, (a, b): Bounds, (lo, hi): Bounds) {
        self.obligations
            .push(format!(r#"["range",{a},{b},{lo},{hi}]"#));
    }

    pub fn relation(&mut self, op: Rel, (a, b): Bounds, (c, d): Bounds, known: &[Rel]) {
        let facts = list(known.iter().map(|rel| quote(rel.text())));
        self.obligations.push(format!(
            r#"["relation","{}",{a},{b},{c},{d},{facts}]"#,
            op.text()
        ));
    }
}

#[derive(Default)]
pub(super) struct Policy {
    obligations: Vec<String>,
    functions: Vec<String>,
}

impl Policy {
    pub fn add(&mut self, f: &Function, evidence: Evidence) {
        self.obligations.extend(evidence.obligations);
        let outputs = list(evidence.outputs.iter().map(|t| quote(t)));
        let calls = list(evidence.calls.iter().map(|(name, granted)| {
            let args = list(granted.iter().map(|t| quote(t)));
            format!("[{},{args}]", quote(name))
        }));
        self.functions.push(format!(
            r#"{{{},"calls":{calls},"outputs":{outputs}}}"#,
            header(f)
        ));
    }

    pub fn json(self) -> String {
        format!(
            r#"{{"obligations":{},"functions":{}}}"#,
            list(self.obligations),
            list(self.functions)
        )
    }
}
