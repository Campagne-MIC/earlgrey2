#![deny(warnings)]

use std::collections::HashMap;
use std::sync::Arc;
use std::{fmt, hash};

pub enum Symbol {
    NonTerm(String),
    // A terminal has a predicate to validate that input is accepted
    Term(String, Box<dyn Fn(&str) -> bool + Send + Sync>),
}

impl Symbol {
    pub fn name(&self) -> &str {
        match self {
            Symbol::NonTerm(name) => name,
            Symbol::Term(name, _) => name,
        }
    }

    pub fn matches(&self, input: &str) -> bool {
        match self {
            Symbol::Term(_, matcher) => matcher(input),
            _ => false,
        }
    }

    pub fn is_terminal(&self) -> bool {
        matches!(self, Symbol::Term(_, _))
    }
}

// Hashable Symbols allow storing them in containers (eg: HashMap)
impl hash::Hash for Symbol {
    fn hash<H: hash::Hasher>(&self, state: &mut H) {
        // A terminal's matcher identity distinguishes equal-name terminals for
        // equality. Hash just the name so moving a terminal cannot change its hash.
        self.name().hash(state);
    }
}

impl PartialEq for Symbol {
    fn eq(&self, other: &Symbol) -> bool {
        match (self, other) {
            (Symbol::Term(s, m1), Symbol::Term(o, m2)) => {
                s == o && std::ptr::addr_eq(m1 as *const _, m2 as *const _)
            }
            (Symbol::NonTerm(s), Symbol::NonTerm(o)) => s == o,
            _ => false,
        }
    }
}

impl Eq for Symbol {}

impl fmt::Debug for Symbol {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Symbol::Term(name, _) => write!(f, "Term({})", name),
            Symbol::NonTerm(name) => write!(f, "NonTerm({})", name),
        }
    }
}

#[derive(PartialEq, Hash)]
pub struct Rule {
    pub head: String,
    pub spec: Vec<Arc<Symbol>>,
}

impl Rule {
    #[cfg(test)]
    pub fn new(head: &str, spec: &[Arc<Symbol>]) -> Self {
        Rule {
            head: head.to_string(),
            spec: spec.iter().cloned().collect(),
        }
    }
}

impl fmt::Display for Rule {
    fn fmt(&self, f: &mut fmt::Formatter) -> std::fmt::Result {
        write!(
            f,
            "{} -> {}",
            self.head,
            self.spec
                .iter()
                .map(|s| s.name())
                .collect::<Vec<_>>()
                .join(" ")
        )
    }
}

impl fmt::Debug for Rule {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{}", self)
    }
}

/// Immutable grammar data may be shared across parser workers. Parse charts
/// and forests remain local to each parser invocation.
#[derive(Clone)]
pub struct Grammar {
    pub start: String,
    pub rules: Vec<Arc<Rule>>,
    /// Priorities keyed by canonical `"head -> sym1 sym2 ..."` form
    /// matching `Rule::to_string()`. Consumed by `EarleyForest` via
    /// `with_priorities_from`. Empty by default.
    pub rule_priorities: HashMap<String, i32>,
}

impl fmt::Debug for Grammar {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        use std::collections::hash_map::Entry;
        let mut group_order = Vec::new();
        let mut rule_groups = HashMap::new();
        for r in &self.rules {
            match rule_groups.entry(&r.head) {
                Entry::Vacant(e) => {
                    group_order.push(&r.head);
                    e.insert(Vec::new()).push(r);
                }
                Entry::Occupied(mut e) => e.get_mut().push(r),
            }
        }
        writeln!(f, "Start: {}", self.start)?;
        for head in group_order {
            writeln!(f)?;
            for rule in rule_groups.get(head).unwrap() {
                writeln!(f, "{}", rule)?;
            }
        }
        Ok(())
    }
}

#[derive(Default)]
pub struct GrammarBuilder {
    symbols: HashMap<String, Arc<Symbol>>,
    rules: Vec<Arc<Rule>>,
    rule_priorities: HashMap<String, i32>,
    error: Option<String>,
}

/// Builds a Gramar while validating existence of Symbols and checking rules.
impl GrammarBuilder {
    fn add_symbol(&mut self, symbol: Symbol, ignore_dups: bool) {
        // Check for duplicate symbols to avoid overwriting by mistake
        if !self.symbols.contains_key(symbol.name()) {
            self.symbols
                .insert(symbol.name().to_string(), Arc::new(symbol));
        } else if !ignore_dups {
            // Convenience for adding symbols programatically
            self.error = Some(format!("Duplicate Symbol: {}", symbol.name()));
        }
    }

    pub fn nonterm(mut self, name: &str) -> Self {
        self.add_symbol(Symbol::NonTerm(name.into()), false);
        self
    }

    pub fn terminal(
        mut self,
        name: &str,
        pred: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.add_symbol(Symbol::Term(name.into(), Box::new(pred)), false);
        self
    }

    pub fn nonterm_try(&mut self, name: &str) {
        self.add_symbol(Symbol::NonTerm(name.into()), true);
    }

    pub fn terminal_try(
        &mut self,
        name: &str,
        pred: impl Fn(&str) -> bool + Send + Sync + 'static,
    ) {
        self.add_symbol(Symbol::Term(name.into(), Box::new(pred)), true);
    }

    // Register new rules for the grammar
    fn add_rule(&mut self, head: &str, spec: &[&str], ignore_dups: bool) {
        // First check that all symbols have been registered (need references)
        if let Some(s) = spec.iter().find(|&n| !self.symbols.contains_key(*n)) {
            self.error = Some(format!("Missing Symbol: {}", s));
            return;
        }
        // Check the head
        if let Some(s) = self.symbols.get(head) {
            if s.is_terminal() {
                self.error = Some(format!("Rule head must be Term: {}", head));
                return;
            }
        } else {
            self.error = Some(format!("Missing Symbol: {}", head));
            return;
        }
        // Build the rule
        let rule = Arc::new(Rule {
            head: head.to_string(),
            spec: spec.iter().map(|&s| self.symbols[s].clone()).collect(),
        });
        // Check this rule is only added once. NOTE: `Arc`s equal on inner value
        if !self.rules.contains(&rule) {
            self.rules.push(rule);
        } else if !ignore_dups {
            self.error = Some(format!("Duplicate Rule: {}", rule));
        }
    }

    pub fn rule(mut self, head: &str, spec: &[&str]) -> Self {
        self.add_rule(head, spec, false);
        self
    }

    pub fn rule_try(&mut self, head: &str, spec: &[&str]) {
        self.add_rule(head, spec, true)
    }

    /// Record a priority for the rule that canonicalises to
    /// `"head -> sym1 sym2 ..."`. Does not verify the rule exists —
    /// callers typically add it right before/after `rule_try`.
    pub fn rule_priority_try(&mut self, head: &str, spec: &[&str], priority: i32) {
        let key = format!("{} -> {}", head, spec.join(" "));
        self.rule_priorities.insert(key, priority);
    }

    pub fn into_grammar(mut self, start: &str) -> Result<Grammar, String> {
        let start = start.into();
        if let Some(s) = self.symbols.get(&start) {
            if s.is_terminal() {
                self.error = Some(format!("Grammar start must be NonTerm: {}", start));
            }
        } else {
            self.error = Some(format!("Missing start Symbol: {}", start));
        }
        self.error.map_or(
            Ok(Grammar {
                start,
                rules: self.rules,
                rule_priorities: self.rule_priorities,
            }),
            Err,
        )
    }

    // Generate unique name for a Symbol (used to build grammar mechanically)
    pub fn unique_symbol_name(&self) -> String {
        format!("<Uniq-{}>", self.symbols.len())
    }
}

///////////////////////////////////////////////////////////////////////////////

#[cfg(test)]
mod tests {
    use super::{Grammar, GrammarBuilder, Rule, Symbol};
    use std::collections::HashSet;

    #[test]
    fn symbol_check_eq_hash() {
        assert_ne!(
            Symbol::NonTerm("X".to_string()),
            Symbol::Term("X".to_string(), Box::new(|_| true))
        );
        // Check that term and non-term of equal name are not the same
        let mut m = HashSet::new();
        m.insert(Symbol::NonTerm("X".to_string()));
        m.insert(Symbol::Term("X".to_string(), Box::new(|_| true)));
        assert_eq!(m.len(), 2);
    }

    #[test]
    fn terminal_matcher_identity_is_reflexive_and_hashable() {
        let terminal = |expected: &'static str| {
            Symbol::Term("token".to_string(), Box::new(move |text| text == expected))
        };
        let first = terminal("first");
        let second = terminal("second");

        assert_eq!(&first, &first);
        assert_ne!(&first, &second);

        let mut terminals = HashSet::new();
        terminals.insert(&first);
        assert!(terminals.contains(&first));
        assert!(!terminals.contains(&second));
        terminals.insert(&second);
        assert_eq!(terminals.len(), 2);

        use std::hash::{DefaultHasher, Hash, Hasher};
        let hash = |symbol: &Symbol| {
            let mut hasher = DefaultHasher::new();
            symbol.hash(&mut hasher);
            hasher.finish()
        };
        let before_move = hash(&first);
        let moved = Box::new(first);
        assert_eq!(before_move, hash(&moved));
    }

    #[test]
    fn symbol_terminal_matches() {
        let term = Symbol::Term(
            "uint".to_string(),
            Box::new(|n| n.chars().all(|c| "1234567890".contains(c))),
        );
        assert_eq!(term.name(), "uint");
        assert!(term.matches("123"));
    }

    #[test]
    fn build_grammar() {
        let g = GrammarBuilder::default()
            .nonterm("Sum")
            .terminal("Num", |n| n.chars().all(|c| "123".contains(c)))
            .terminal("+", |n| n == "+")
            .rule("Sum", &["Sum", "+", "Num"])
            .rule("Sum", &["Num"])
            .into_grammar("Sum");
        let grammar = g.unwrap();
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<Grammar>();
        assert_send_sync::<Rule>();
        assert_send_sync::<Symbol>();
        let moved = grammar.clone();
        let returned = std::thread::spawn(move || {
            // The grammar crosses the boundary; the chart and forest are born
            // and dropped entirely on this worker.
            assert!(
                crate::EarleyParser::new(moved.clone())
                    .parse(["1", "+", "2"].into_iter())
                    .is_ok()
            );
            moved
        })
        .join()
        .unwrap();
        assert!(std::ptr::eq(&*grammar.rules[0], &*returned.rules[0]));
        assert!(
            crate::EarleyParser::new(grammar)
                .parse(["1", "+", "2"].into_iter())
                .is_ok()
        );
    }

    #[test]
    fn grammar_has_dup_symbol() {
        let g = GrammarBuilder::default()
            .nonterm("Sum")
            .nonterm("Sum")
            .into_grammar("Sum");
        assert_eq!(g.unwrap_err(), "Duplicate Symbol: Sum");
    }

    #[test]
    fn grammar_has_dup_rule() {
        let g = GrammarBuilder::default()
            .nonterm("Sum")
            .terminal("Num", |n| n.chars().all(|c| "123".contains(c)))
            .terminal("+", |n| n == "+")
            .rule("Sum", &["Sum", "+", "Num"])
            .rule("Sum", &["Sum", "+", "Num"])
            .rule("Sum", &["Num"])
            .into_grammar("Sum");
        assert_eq!(g.unwrap_err(), "Duplicate Rule: Sum -> Sum + Num");
    }

    #[test]
    fn grammar_rule_head_nonterm() {
        let g = GrammarBuilder::default()
            .nonterm("Sum")
            .terminal("Num", |n| n.chars().all(|c| "123".contains(c)))
            .terminal("+", |n| n == "+")
            .rule("Sum", &["Sum", "+", "Num"])
            .rule("Sum", &["Num"])
            .into_grammar("Num");
        assert_eq!(g.unwrap_err(), "Grammar start must be NonTerm: Num");
    }

    #[test]
    fn grammar_missing_symbol() {
        let g = GrammarBuilder::default()
            .nonterm("Sum")
            .terminal("Num", |n| n.chars().all(|c| "123".contains(c)))
            .rule("Sum", &["Num"])
            .into_grammar("Xum");
        assert_eq!(g.unwrap_err(), "Missing start Symbol: Xum");

        // Check missing symbol in rule body
        let g = GrammarBuilder::default()
            .nonterm("Sum")
            .terminal("Num", |n| n.chars().all(|c| "123".contains(c)))
            .rule("Sum", &["Num", "+", "Num"])
            .into_grammar("Sum");
        assert_eq!(g.unwrap_err(), "Missing Symbol: +");

        // Check missing rule head symbol
        let g = GrammarBuilder::default()
            .nonterm("Sum")
            .terminal("Num", |n| n.chars().all(|c| "123".contains(c)))
            .rule("Rum", &["Num"])
            .into_grammar("Sum");
        assert_eq!(g.unwrap_err(), "Missing Symbol: Rum");
    }
}
