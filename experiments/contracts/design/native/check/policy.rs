//! Policy replay is independent of the plan. Report every obligation and
//! every call, including sites on arms that a given input might never take.
use super::{Bounds, FnDecl, Rel};
use crate::json::quote;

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
    pub fn add(&mut self, module: &str, public: bool, f: &FnDecl, evidence: Evidence) {
        self.obligations.extend(evidence.obligations);
        let grants = list(
            f.params
                .iter()
                .filter(|(m, _, _)| m == "using")
                .map(|(_, _, t)| quote(t)),
        );
        let outputs = list(evidence.outputs.iter().map(|t| quote(t)));
        let calls = list(evidence.calls.iter().map(|(name, granted)| {
            let args = list(granted.iter().map(|t| quote(t)));
            format!("[{},{args}]", quote(name))
        }));
        self.functions.push(format!(
            r#"{{"name":{},"module":{},"public":{public},"using":{grants},"calls":{calls},"outputs":{outputs}}}"#,
            quote(&f.name), quote(module)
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
