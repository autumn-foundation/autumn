//! Route attribution: the route graph and the WCAG roll-up.

use std::collections::{BTreeSet, HashMap};

use super::report::{Finding, RouteConformance, WcagCriterion};
use super::routes::{FnDecl, RouteDecl};

/// The call graph rooted at each declared route.
pub(super) struct RouteGraph<'a> {
    fns: &'a [FnDecl],
    /// One entry per route: its declaration, its handler, and every function it
    /// statically reaches.
    routes: Vec<(RouteDecl, usize, BTreeSet<usize>)>,
}

impl<'a> RouteGraph<'a> {
    pub(super) fn build(fns: &'a [FnDecl]) -> Self {
        // A name defined more than once is unresolvable, so it is not indexed.
        let mut by_name: HashMap<&str, Option<usize>> = HashMap::new();
        for (index, decl) in fns.iter().enumerate().filter(|(_, d)| d.callable) {
            by_name
                .entry(decl.name.as_str())
                .and_modify(|slot| *slot = None)
                .or_insert(Some(index));
        }
        // The same per body: the helpers a function declares at its top level.
        let mut local: HashMap<(usize, &str), Option<usize>> = HashMap::new();
        for (index, decl) in fns.iter().enumerate() {
            if let Some(owner) = decl.owner {
                local
                    .entry((owner, decl.name.as_str()))
                    .and_modify(|slot| *slot = None)
                    .or_insert(Some(index));
            }
        }
        // A helper in an inner block (or an `impl` in a body) can shadow the
        // name anywhere in its outermost function, and the scan does not track
        // blocks: such a name resolves to nothing there.
        let hidden: BTreeSet<(usize, &str)> = fns
            .iter()
            .filter(|decl| decl.owner.is_none())
            .filter_map(|decl| decl.top.map(|top| (top, decl.name.as_str())))
            .collect();
        // A bare call reaches the nearest helper of that name: one declared in
        // the caller's body, then in each enclosing body, then a free item.
        let resolve = |from: usize, name: &str| -> Option<usize> {
            if let Some(path) = name.strip_prefix("::") {
                return by_name.get(path).copied().flatten();
            }
            if hidden.contains(&(fns[from].top.unwrap_or(from), name)) {
                return None;
            }
            let mut scope = Some(from);
            while let Some(owner) = scope {
                if let Some(slot) = local.get(&(owner, name)) {
                    return *slot;
                }
                scope = fns[owner].owner;
            }
            by_name.get(name).copied().flatten()
        };

        let mut routes = Vec::new();
        for (index, decl) in fns.iter().enumerate() {
            for route in &decl.routes {
                let mut reached = BTreeSet::new();
                let mut stack = vec![index];
                while let Some(current) = stack.pop() {
                    if !reached.insert(current) {
                        continue;
                    }
                    for call in &fns[current].calls {
                        if let Some(target) = resolve(current, call) {
                            stack.push(target);
                        }
                    }
                }
                routes.push((route.clone(), index, reached));
            }
        }
        Self { fns, routes }
    }

    /// The innermost function whose span contains `file:line:column`.
    ///
    /// Position is compared with the column, not the line alone: two functions
    /// can share a line (`fn a() { … } fn b() { … }`), and a line-only
    /// comparison would hand one of them the other's markup.
    fn enclosing_fn(&self, file: &str, at: (usize, usize)) -> Option<usize> {
        self.fns
            .iter()
            .enumerate()
            .filter(|(_, decl)| decl.file == file && decl.start <= at && at <= decl.end)
            .min_by_key(|(_, decl)| (decl.end.0 - decl.start.0, decl.end.1))
            .map(|(index, _)| index)
    }

    /// Indices of the routes reaching the markup at `file:line:column`.
    ///
    /// Routes are identified by index, not by their `"METHOD /path"` key: paths
    /// are declared rather than mounted, so two handlers can legitimately
    /// declare the same one, and keying by the string would report a clean
    /// handler as failing for its namesake's defect.
    pub(super) fn routes_reaching(&self, file: &str, at: (usize, usize)) -> Vec<usize> {
        let Some(target) = self.enclosing_fn(file, at) else {
            return Vec::new();
        };
        self.routes
            .iter()
            .enumerate()
            .filter(|(_, (_, _, reached))| reached.contains(&target))
            .map(|(index, _)| index)
            .collect()
    }

    /// The display keys for a set of route indices, sorted and deduplicated.
    pub(super) fn display_keys(&self, indices: &[usize]) -> Vec<String> {
        let mut keys: Vec<String> = indices
            .iter()
            .map(|index| route_key(&self.routes[*index].0))
            .collect();
        keys.sort();
        keys.dedup();
        keys
    }

    /// Per-route conformance, sorted by path then method. `reaching` holds the
    /// route indices of each finding, in finding order.
    pub(super) fn conformance(&self, reaching: &[Vec<usize>]) -> Vec<RouteConformance> {
        let mut out: Vec<RouteConformance> = self
            .routes
            .iter()
            .enumerate()
            .map(|(index, (route, handler, _))| {
                let count = reaching.iter().filter(|hit| hit.contains(&index)).count();
                RouteConformance {
                    method: route.method.to_owned(),
                    path: route.path.clone(),
                    handler: self.fns[*handler].name.clone(),
                    file: self.fns[*handler].file.clone(),
                    line: self.fns[*handler].start.0,
                    findings: count,
                    status: if count == 0 { "pass" } else { "fail" },
                }
            })
            .collect();
        out.sort_by(|a, b| (&a.path, &a.method, &a.handler).cmp(&(&b.path, &b.method, &b.handler)));
        out
    }
}

/// `"GET /settings"` — the display key a finding and a route agree on.
pub(super) fn route_key(route: &RouteDecl) -> String {
    format!("{} {}", route.method, route.path)
}

/// Roll findings up by WCAG success criterion, splitting the multi-criterion
/// rules (`label` covers 1.3.1, 3.3.2 and 4.1.2) so each criterion reports on
/// its own — the view a conformance claim is written against.
pub(super) fn roll_up_wcag(findings: &[Finding]) -> Vec<WcagCriterion> {
    let mut by_criterion: std::collections::BTreeMap<&str, (BTreeSet<&'static str>, usize)> =
        std::collections::BTreeMap::new();
    for finding in findings {
        for criterion in finding.wcag.split('/').map(str::trim) {
            let entry = by_criterion.entry(criterion).or_default();
            entry.0.insert(finding.rule_id);
            entry.1 += 1;
        }
    }
    by_criterion
        .into_iter()
        .map(|(criterion, (rules, findings))| WcagCriterion {
            criterion: criterion.to_owned(),
            rules: rules.into_iter().collect(),
            findings,
        })
        .collect()
}
