//! Unsigned arithmetic and immutable path refinements. A comparison is the
//! subset of possible orderings it accepts, so implication reduces to subset.
use super::{BTreeMap, Bounds, Checked, Lower, Value};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Rel {
    Lt = 1,
    Eq = 2,
    Gt = 4,
    Le = 3,
    Ge = 6,
    Ne = 5,
}

impl Rel {
    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "<" => Self::Lt,
            "==" => Self::Eq,
            ">" => Self::Gt,
            "<=" => Self::Le,
            ">=" => Self::Ge,
            "!=" => Self::Ne,
            _ => return None,
        })
    }

    pub fn text(self) -> &'static str {
        match self {
            Self::Lt => "<",
            Self::Eq => "==",
            Self::Gt => ">",
            Self::Le => "<=",
            Self::Ge => ">=",
            Self::Ne => "!=",
        }
    }

    fn reverse(self) -> Self {
        match self {
            Self::Lt => Self::Gt,
            Self::Gt => Self::Lt,
            Self::Le => Self::Ge,
            Self::Ge => Self::Le,
            _ => self,
        }
    }

    fn negate(self) -> Self {
        match self {
            Self::Lt => Self::Ge,
            Self::Ge => Self::Lt,
            Self::Le => Self::Gt,
            Self::Gt => Self::Le,
            Self::Eq => Self::Ne,
            Self::Ne => Self::Eq,
        }
    }

    fn implies(self, other: Self) -> bool {
        self as u8 & !(other as u8) == 0
    }

    fn holds(self, (a, b): Bounds, (c, d): Bounds) -> bool {
        // A shared endpoint means equality is possible.
        (a >= d || Self::Lt.implies(self))
            && (b < c || a > d || Self::Eq.implies(self))
            && (b <= c || Self::Gt.implies(self))
    }
}

pub(super) struct Guard(pub Rel, pub Value, pub Value);

#[derive(Clone, Default)]
pub(super) struct Facts {
    bounds: BTreeMap<String, Bounds>,
    relations: BTreeMap<(String, String), Vec<Rel>>,
}

impl Facts {
    pub fn refine(&self, v: &mut Value) {
        if let Some(b) = v.path.as_ref().and_then(|p| self.bounds.get(p)) {
            v.bounds = *b;
        }
    }

    pub fn record(&mut self, lhs: &str, op: Rel, rhs: &str) {
        for (a, r, b) in [(lhs, op, rhs), (rhs, op.reverse(), lhs)] {
            let known = self
                .relations
                .entry((a.to_owned(), b.to_owned()))
                .or_default();
            if !known.contains(&r) {
                known.push(r);
            }
        }
    }

    fn known(&self, x: &Value, y: &Value) -> Vec<Rel> {
        let (Some(a), Some(b)) = (&x.path, &y.path) else {
            return vec![];
        };
        let mut known = self
            .relations
            .get(&(a.clone(), b.clone()))
            .cloned()
            .unwrap_or_default();
        if a == b && !known.contains(&Rel::Eq) {
            known.push(Rel::Eq);
        }
        known.sort_by_key(|r| r.text());
        known
    }

    // A contradictory interval means this arm is unreachable. Do not install
    // an empty range or wrap at the endpoints of the u64 domain.
    fn narrow(&mut self, v: &Value, rel: Rel, (lo, hi): Bounds) -> Option<()> {
        let path = v.path.as_ref()?;
        let (mut a, mut b) = v.bounds;
        match rel {
            Rel::Lt => b = b.min(hi.checked_sub(1)?),
            Rel::Le => b = b.min(hi),
            Rel::Gt => a = a.max(lo.checked_add(1)?),
            Rel::Ge => a = a.max(lo),
            Rel::Eq => {
                a = a.max(lo);
                b = b.min(hi);
            }
            Rel::Ne if lo == hi => {
                if a == lo {
                    a = a.checked_add(1)?;
                }
                if b == hi {
                    b = b.checked_sub(1)?;
                }
            }
            Rel::Ne => {}
        }
        if a <= b {
            self.bounds.insert(path.clone(), (a, b));
        }
        Some(())
    }

    pub fn assume(&mut self, test: Option<&Guard>, positive: bool) {
        let Some(Guard(rel, x, y)) = test else { return };
        let rel = if positive { *rel } else { rel.negate() };
        if let (Some(a), Some(b)) = (&x.path, &y.path) {
            self.record(a, rel, b);
        }
        self.narrow(x, rel, y.bounds);
        self.narrow(y, rel.reverse(), x.bounds);
    }
}

impl Lower<'_> {
    pub(super) fn unsigned(&self, v: &Value, at: &str) -> Checked<()> {
        require!(
            self.world.ranges.contains_key(v.ty.as_str()),
            at,
            "expected unsigned value, found {}",
            v.ty
        );
        Ok(())
    }

    pub(super) fn expect(&mut self, v: &Value, ty: &str, at: &str) -> Checked<()> {
        if let Some(&(lo, hi)) = self.world.ranges.get(ty) {
            self.unsigned(v, at)?;
            let (a, b) = v.bounds;
            if ty != "u64" {
                self.evidence.range((a, b), (lo, hi));
            }
            require!(
                lo <= a && b <= hi,
                at,
                "cannot establish {ty} ({lo}..{hi}) from {a}..{b}"
            );
        } else {
            require!(ty == v.ty, at, "expected {ty}, found {}", v.ty);
        }
        Ok(())
    }

    pub(super) fn prove(&mut self, a: &Value, r: Rel, b: &Value) -> bool {
        let known = self.flow.facts.known(a, b);
        self.evidence.relation(r, a.bounds, b.bounds, &known);
        r.holds(a.bounds, b.bounds) || known.iter().any(|fact| fact.implies(r))
    }

    pub(super) fn safe_binary(&mut self, x: &Value, op: &str, y: &Value) -> bool {
        let (v, legal) = match op {
            "-" => return self.prove(x, Rel::Ge, y),
            "+" => (x, (0, u64::MAX - y.bounds.1)),
            "*" => (x, (0, u64::MAX / y.bounds.1.max(1))),
            "/" | "%" => (y, (1, u64::MAX)),
            _ => return false,
        };
        self.evidence.range(v.bounds, legal);
        legal.0 <= v.bounds.0 && v.bounds.1 <= legal.1
    }
}

#[test]
fn comparisons_match_enumeration() {
    use Rel::*;
    let relations = [Lt, Le, Eq, Ne, Ge, Gt];
    let test = |r, a, b| match r {
        Lt => a < b,
        Le => a <= b,
        Eq => a == b,
        Ne => a != b,
        Ge => a >= b,
        Gt => a > b,
    };
    // Every relative order and every overlap between two closed intervals
    // can be represented by four ordered endpoints.
    for op in relations {
        for a in 0..4 {
            for b in a..4 {
                for c in 0..4 {
                    for d in c..4 {
                        let all = (a..=b).all(|x| (c..=d).all(|y| test(op, x, y)));
                        assert_eq!(op.holds((a, b), (c, d)), all);
                    }
                }
            }
        }
        for other in relations {
            let implies = (0..2).all(|x| (0..2).all(|y| !test(op, x, y) || test(other, x, y)));
            assert_eq!(op.implies(other), implies);
        }
        for x in 0..2 {
            for y in 0..2 {
                assert_eq!(test(op, x, y), test(op.reverse(), y, x));
                assert_ne!(test(op, x, y), test(op.negate(), x, y));
            }
        }
    }
}
