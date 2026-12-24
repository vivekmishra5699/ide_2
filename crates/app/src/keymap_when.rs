//! `when` clauses of key bindings, in VS Code's syntax:
//! `editorTextFocus && !editorReadonly`, `editorLangId == python`,
//! `resourceFilename =~ /^test_/`, `(a || b) && !c`, `debugState != 'running'`.
//!
//! Operators: `!`, `&&`, `||`, parentheses, `==` / `!=` (also `===` / `!==`),
//! `=~ /regex/flags`, and the numeric `>`, `>=`, `<`, `<=`. A bare key is
//! true when its value is truthy (true, a non-empty string, a non-zero
//! number). Values on the right may be quoted (`'a b'`, `"a b"`) or bare.
//! A key the app does not know is undefined: false, and equal to nothing.

use std::fmt;

/// A context value as the app reports it.
#[derive(Clone, Debug, PartialEq)]
pub enum CtxValue {
    Undefined,
    Bool(bool),
    Str(String),
    Num(f64),
}

impl CtxValue {
    fn truthy(&self) -> bool {
        match self {
            CtxValue::Undefined => false,
            CtxValue::Bool(b) => *b,
            CtxValue::Str(s) => !s.is_empty(),
            CtxValue::Num(n) => *n != 0.0,
        }
    }

    /// The value as `==` compares it.
    fn text(&self) -> Option<String> {
        match self {
            CtxValue::Undefined => None,
            CtxValue::Bool(b) => Some(b.to_string()),
            CtxValue::Str(s) => Some(s.clone()),
            CtxValue::Num(n) => Some(if n.fract() == 0.0 { format!("{}", *n as i64) } else { n.to_string() }),
        }
    }

    fn number(&self) -> Option<f64> {
        match self {
            CtxValue::Num(n) => Some(*n),
            CtxValue::Str(s) => s.trim().parse().ok(),
            _ => None,
        }
    }
}

/// Answers context keys (`editorTextFocus`, `editorLangId`…).
pub trait Context {
    fn get(&self, key: &str) -> CtxValue;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cmp {
    Gt,
    Ge,
    Lt,
    Le,
}

/// A parsed `when` clause.
#[derive(Clone, Debug)]
pub enum When {
    True,
    False,
    Has(String),
    Not(Box<When>),
    And(Vec<When>),
    Or(Vec<When>),
    Eq(String, String),
    Ne(String, String),
    Regex(String, regex::Regex),
    Num(String, Cmp, f64),
}

impl PartialEq for When {
    fn eq(&self, other: &Self) -> bool {
        self.to_string() == other.to_string()
    }
}

impl When {
    pub fn eval(&self, ctx: &dyn Context) -> bool {
        match self {
            When::True => true,
            When::False => false,
            When::Has(k) => ctx.get(k).truthy(),
            When::Not(w) => !w.eval(ctx),
            When::And(v) => v.iter().all(|w| w.eval(ctx)),
            When::Or(v) => v.iter().any(|w| w.eval(ctx)),
            When::Eq(k, v) => ctx.get(k).text().is_some_and(|t| &t == v),
            When::Ne(k, v) => !ctx.get(k).text().is_some_and(|t| &t == v),
            When::Regex(k, re) => ctx.get(k).text().is_some_and(|t| re.is_match(&t)),
            When::Num(k, op, n) => ctx.get(k).number().is_some_and(|x| match op {
                Cmp::Gt => x > *n,
                Cmp::Ge => x >= *n,
                Cmp::Lt => x < *n,
                Cmp::Le => x <= *n,
            }),
        }
    }

    /// Whether some context makes both clauses true (a cheap, conservative
    /// answer for conflict display: only `k` against `!k`, and two
    /// different values asked of one key, rule an overlap out).
    pub fn may_overlap(a: Option<&When>, b: Option<&When>) -> bool {
        let (Some(a), Some(b)) = (a, b) else { return true };
        let (la, lb) = (a.literals(), b.literals());
        let (Some(la), Some(lb)) = (la, lb) else { return true };
        for x in &la {
            for y in &lb {
                if x.contradicts(y) {
                    return false;
                }
            }
        }
        true
    }

    /// The terms of a plain conjunction (`a && !b && c == x`), or `None`
    /// when the clause has an `||` somewhere.
    fn literals(&self) -> Option<Vec<&When>> {
        match self {
            When::And(v) => {
                let mut out = Vec::new();
                for w in v {
                    out.extend(w.literals()?);
                }
                Some(out)
            }
            When::Or(_) => None,
            w => Some(vec![w]),
        }
    }

    fn contradicts(&self, other: &When) -> bool {
        match (self, other) {
            (When::Has(k), When::Not(n)) | (When::Not(n), When::Has(k)) => matches!(&**n, When::Has(j) if j == k),
            (When::Eq(k, v), When::Eq(j, w)) => k == j && v != w,
            (When::Eq(k, v), When::Ne(j, w)) | (When::Ne(j, w), When::Eq(k, v)) => k == j && v == w,
            (When::True, When::False) | (When::False, When::True) => true,
            _ => false,
        }
    }
}

fn quote(v: &str) -> String {
    if !v.is_empty() && v.chars().all(|c| c.is_alphanumeric() || "_.-:/$@#".contains(c)) {
        v.to_string()
    } else {
        format!("'{}'", v.replace('\'', "\\'"))
    }
}

impl fmt::Display for When {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let paren = |w: &When| match w {
            When::Or(_) | When::And(_) => format!("({w})"),
            _ => w.to_string(),
        };
        match self {
            When::True => write!(f, "true"),
            When::False => write!(f, "false"),
            When::Has(k) => write!(f, "{k}"),
            When::Not(w) => write!(f, "!{}", paren(w)),
            When::And(v) => write!(f, "{}", v.iter().map(|w| if matches!(w, When::Or(_)) { format!("({w})") } else { w.to_string() }).collect::<Vec<_>>().join(" && ")),
            When::Or(v) => write!(f, "{}", v.iter().map(|w| w.to_string()).collect::<Vec<_>>().join(" || ")),
            When::Eq(k, v) => write!(f, "{k} == {}", quote(v)),
            When::Ne(k, v) => write!(f, "{k} != {}", quote(v)),
            When::Regex(k, re) => write!(f, "{k} =~ /{}/", re.as_str().trim_start_matches("(?i)")),
            When::Num(k, op, n) => write!(
                f,
                "{k} {} {n}",
                match op {
                    Cmp::Gt => ">",
                    Cmp::Ge => ">=",
                    Cmp::Lt => "<",
                    Cmp::Le => "<=",
                }
            ),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    LParen,
    RParen,
    Not,
    And,
    Or,
    Eq,
    Ne,
    Match,
    Gt,
    Ge,
    Lt,
    Le,
    Word(String),
    /// A quoted string (never a key).
    Quoted(String),
    /// `/pattern/flags` after `=~`.
    Regex(String, String),
}

fn tokenize(src: &str) -> Result<Vec<Tok>, String> {
    let chars: Vec<char> = src.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let next = chars.get(i + 1).copied();
        match c {
            ' ' | '\t' | '\n' | '\r' => i += 1,
            '(' => {
                out.push(Tok::LParen);
                i += 1;
            }
            ')' => {
                out.push(Tok::RParen);
                i += 1;
            }
            '&' if next == Some('&') => {
                out.push(Tok::And);
                i += 2;
            }
            '|' if next == Some('|') => {
                out.push(Tok::Or);
                i += 2;
            }
            '!' if next == Some('=') => {
                out.push(Tok::Ne);
                i += if chars.get(i + 2) == Some(&'=') { 3 } else { 2 };
            }
            '!' => {
                out.push(Tok::Not);
                i += 1;
            }
            '=' if next == Some('=') => {
                out.push(Tok::Eq);
                i += if chars.get(i + 2) == Some(&'=') { 3 } else { 2 };
            }
            '=' if next == Some('~') => {
                out.push(Tok::Match);
                i += 2;
                while chars.get(i).is_some_and(|c| c.is_whitespace()) {
                    i += 1;
                }
                if chars.get(i) != Some(&'/') {
                    return Err("=~ needs a /regular expression/".into());
                }
                i += 1;
                let mut pat = String::new();
                loop {
                    match chars.get(i) {
                        None => return Err("unterminated /regular expression/".into()),
                        Some('\\') if chars.get(i + 1) == Some(&'/') => {
                            pat.push('/');
                            i += 2;
                        }
                        Some('\\') => {
                            pat.push('\\');
                            if let Some(&n) = chars.get(i + 1) {
                                pat.push(n);
                            }
                            i += 2;
                        }
                        Some('/') => {
                            i += 1;
                            break;
                        }
                        Some(&ch) => {
                            pat.push(ch);
                            i += 1;
                        }
                    }
                }
                let mut flags = String::new();
                while let Some(&f) = chars.get(i).filter(|f| f.is_ascii_alphabetic()) {
                    flags.push(f);
                    i += 1;
                }
                out.push(Tok::Regex(pat, flags));
            }
            '>' | '<' => {
                let eq = next == Some('=');
                out.push(match (c, eq) {
                    ('>', false) => Tok::Gt,
                    ('>', true) => Tok::Ge,
                    ('<', false) => Tok::Lt,
                    _ => Tok::Le,
                });
                i += if eq { 2 } else { 1 };
            }
            '\'' | '"' => {
                let q = c;
                i += 1;
                let mut s = String::new();
                loop {
                    match chars.get(i) {
                        None => return Err("unterminated string".into()),
                        Some('\\') if chars.get(i + 1).is_some() => {
                            s.push(chars[i + 1]);
                            i += 2;
                        }
                        Some(&ch) if ch == q => {
                            i += 1;
                            break;
                        }
                        Some(&ch) => {
                            s.push(ch);
                            i += 1;
                        }
                    }
                }
                out.push(Tok::Quoted(s));
            }
            '&' | '|' | '=' => return Err(format!("'{c}' alone (did you mean '{c}{c}'?)")),
            _ => {
                let start = i;
                while i < chars.len() && !matches!(chars[i], ' ' | '\t' | '\n' | '\r' | '(' | ')' | '!' | '=' | '&' | '|' | '<' | '>' | '\'' | '"') {
                    i += 1;
                }
                out.push(Tok::Word(chars[start..i].iter().collect()));
            }
        }
    }
    Ok(out)
}

struct Parser {
    toks: Vec<Tok>,
    pos: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.pos)
    }

    fn or(&mut self) -> Result<When, String> {
        let mut v = vec![self.and()?];
        while self.peek() == Some(&Tok::Or) {
            self.pos += 1;
            v.push(self.and()?);
        }
        Ok(if v.len() == 1 { v.pop().unwrap_or(When::True) } else { When::Or(v) })
    }

    fn and(&mut self) -> Result<When, String> {
        let mut v = vec![self.unary()?];
        while self.peek() == Some(&Tok::And) {
            self.pos += 1;
            v.push(self.unary()?);
        }
        Ok(if v.len() == 1 { v.pop().unwrap_or(When::True) } else { When::And(v) })
    }

    fn unary(&mut self) -> Result<When, String> {
        if self.peek() == Some(&Tok::Not) {
            self.pos += 1;
            return Ok(When::Not(Box::new(self.unary()?)));
        }
        self.primary()
    }

    fn value(&mut self) -> Result<String, String> {
        match self.toks.get(self.pos).cloned() {
            Some(Tok::Word(w)) | Some(Tok::Quoted(w)) => {
                self.pos += 1;
                Ok(w)
            }
            Some(t) => Err(format!("expected a value, found {}", show(&t))),
            None => Err("expected a value at the end".into()),
        }
    }

    fn primary(&mut self) -> Result<When, String> {
        match self.toks.get(self.pos).cloned() {
            Some(Tok::LParen) => {
                self.pos += 1;
                let w = self.or()?;
                if self.peek() != Some(&Tok::RParen) {
                    return Err("missing ')'".into());
                }
                self.pos += 1;
                Ok(w)
            }
            Some(Tok::Word(w)) => {
                self.pos += 1;
                if w == "true" {
                    return Ok(When::True);
                }
                if w == "false" {
                    return Ok(When::False);
                }
                if w == "in" || w == "not" {
                    return Err(format!("'{w}' is not supported"));
                }
                match self.peek().cloned() {
                    Some(Tok::Eq) => {
                        self.pos += 1;
                        Ok(When::Eq(w, self.value()?))
                    }
                    Some(Tok::Ne) => {
                        self.pos += 1;
                        Ok(When::Ne(w, self.value()?))
                    }
                    Some(Tok::Match) => {
                        self.pos += 1;
                        match self.toks.get(self.pos).cloned() {
                            Some(Tok::Regex(pat, flags)) => {
                                self.pos += 1;
                                let pat = if flags.contains('i') { format!("(?i){pat}") } else { pat };
                                let re = regex::Regex::new(&pat).map_err(|e| format!("bad regular expression: {e}"))?;
                                Ok(When::Regex(w, re))
                            }
                            _ => Err("=~ needs a /regular expression/".into()),
                        }
                    }
                    Some(op @ (Tok::Gt | Tok::Ge | Tok::Lt | Tok::Le)) => {
                        self.pos += 1;
                        let v = self.value()?;
                        let n: f64 = v.parse().map_err(|_| format!("'{v}' is not a number"))?;
                        let op = match op {
                            Tok::Gt => Cmp::Gt,
                            Tok::Ge => Cmp::Ge,
                            Tok::Lt => Cmp::Lt,
                            _ => Cmp::Le,
                        };
                        Ok(When::Num(w, op, n))
                    }
                    Some(Tok::Word(next)) if next == "in" || next == "not" => Err("'in' / 'not in' is not supported".into()),
                    _ => Ok(When::Has(w)),
                }
            }
            Some(t) => Err(format!("unexpected {}", show(&t))),
            None => Err("the clause is empty or ends early".into()),
        }
    }
}

fn show(t: &Tok) -> String {
    match t {
        Tok::LParen => "'('".into(),
        Tok::RParen => "')'".into(),
        Tok::Not => "'!'".into(),
        Tok::And => "'&&'".into(),
        Tok::Or => "'||'".into(),
        Tok::Eq => "'=='".into(),
        Tok::Ne => "'!='".into(),
        Tok::Match => "'=~'".into(),
        Tok::Gt => "'>'".into(),
        Tok::Ge => "'>='".into(),
        Tok::Lt => "'<'".into(),
        Tok::Le => "'<='".into(),
        Tok::Word(w) => format!("'{w}'"),
        Tok::Quoted(w) => format!("'{w}'"),
        Tok::Regex(p, _) => format!("/{p}/"),
    }
}

/// Parse a clause. An empty one is `None` (always true).
pub fn parse(src: &str) -> Result<Option<When>, String> {
    if src.trim().is_empty() {
        return Ok(None);
    }
    let toks = tokenize(src)?;
    let mut p = Parser { toks, pos: 0 };
    let w = p.or()?;
    if let Some(t) = p.peek() {
        return Err(format!("unexpected {} after the clause", show(t)));
    }
    Ok(Some(w))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    struct Map(HashMap<&'static str, CtxValue>);
    impl Context for Map {
        fn get(&self, key: &str) -> CtxValue {
            self.0.get(key).cloned().unwrap_or(CtxValue::Undefined)
        }
    }

    fn ctx() -> Map {
        Map(HashMap::from([
            ("editorTextFocus", CtxValue::Bool(true)),
            ("terminalFocus", CtxValue::Bool(false)),
            ("editorLangId", CtxValue::Str("python".into())),
            ("resourceFilename", CtxValue::Str("test_app.py".into())),
            ("debugState", CtxValue::Str("stopped".into())),
            ("count", CtxValue::Num(3.0)),
            ("empty", CtxValue::Str(String::new())),
        ]))
    }

    fn eval(s: &str) -> bool {
        parse(s).unwrap_or_else(|e| panic!("{s}: {e}")).map_or(true, |w| w.eval(&ctx()))
    }

    #[test]
    fn operators() {
        assert!(eval("editorTextFocus"));
        assert!(!eval("terminalFocus"));
        assert!(eval("!terminalFocus"));
        assert!(eval("editorTextFocus && !terminalFocus"));
        assert!(eval("terminalFocus || editorTextFocus"));
        assert!(!eval("terminalFocus || unknownKey"));
        assert!(eval("editorLangId == python"));
        assert!(eval("editorLangId == 'python'"));
        assert!(eval("editorLangId === \"python\""));
        assert!(!eval("editorLangId != python"));
        assert!(eval("editorLangId != rust"));
        assert!(eval("debugState == stopped && editorTextFocus"));
        assert!(eval("resourceFilename =~ /^test_.*\\.py$/"));
        assert!(eval("resourceFilename =~ /^TEST_/i"));
        assert!(!eval("resourceFilename =~ /^spec/"));
        assert!(eval("count > 2 && count <= 3"));
        assert!(!eval("count >= 4"));
        assert!(!eval("empty"));
        assert!(eval("terminalFocus == false"));
        assert!(eval("editorTextFocus == true"));
        assert!(eval(""));
        assert!(eval("true"));
        assert!(!eval("false"));
        // An unknown key equals nothing, and != everything.
        assert!(!eval("nope == x"));
        assert!(eval("nope != x"));
    }

    #[test]
    fn precedence_and_parentheses() {
        // && binds tighter than ||.
        assert!(eval("terminalFocus && editorTextFocus || editorTextFocus"));
        assert!(!eval("terminalFocus && (editorTextFocus || editorTextFocus)"));
        assert!(eval("!(terminalFocus || unknown)"));
        assert!(eval("!!editorTextFocus"));
        assert!(eval("((editorTextFocus))"));
    }

    #[test]
    fn errors_say_what_is_wrong() {
        for bad in ["a &&", "(a", "a == ", "a & b", "a =~ x", "a =~ /x", "a > b", ")", "a b", "'x", "a in b"] {
            assert!(parse(bad).is_err(), "{bad} should not parse");
        }
        assert!(parse("a =~ /(/").unwrap_err().contains("regular expression"));
    }

    #[test]
    fn display_round_trips() {
        for s in ["a && !b", "a || b && c", "editorLangId == python", "(a || b) && c", "x =~ /^t/", "n >= 2", "v == 'a b'"] {
            let w = parse(s).unwrap().unwrap();
            let again = parse(&w.to_string()).unwrap().unwrap();
            assert_eq!(w, again, "{s} → {w}");
        }
        assert_eq!(parse("a&&!b").unwrap().unwrap().to_string(), "a && !b");
    }

    #[test]
    fn overlap() {
        let p = |s: &str| parse(s).unwrap();
        assert!(!When::may_overlap(p("terminalFocus").as_ref(), p("!terminalFocus").as_ref()));
        assert!(!When::may_overlap(p("a && editorLangId == rust").as_ref(), p("editorLangId == go").as_ref()));
        assert!(When::may_overlap(p("terminalFocus").as_ref(), p("editorTextFocus").as_ref()));
        assert!(When::may_overlap(None, p("terminalFocus").as_ref()));
        assert!(When::may_overlap(p("a || b").as_ref(), p("!a").as_ref()));
    }
}
