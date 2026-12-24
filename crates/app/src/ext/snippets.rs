//! Snippets from extensions: VS Code snippet files and the variables their
//! bodies may use.
//!
//! A snippet file maps names to `{ prefix, body, description }`. Bodies are
//! written in the same placeholder syntax language servers use (`$1`,
//! `${2:default}`), plus *variables* (`$TM_FILENAME_BASE`, `${CURRENT_YEAR}`)
//! and regex *transforms* of them. `resolve` substitutes the variables, so
//! what is left is plain placeholder syntax the editor's existing snippet
//! insertion understands.

use std::path::Path;

use serde_json::Value;

#[derive(Clone, Debug, PartialEq)]
pub struct Snippet {
    /// What is typed to get it.
    pub prefix: String,
    /// The snippet's name in its file ("Console log").
    pub name: String,
    /// Body in snippet syntax, lines joined with `\n`.
    pub body: String,
    pub description: String,
    /// Language ids it is limited to (from a global snippet file's `scope`);
    /// empty = wherever its file applies.
    pub scope: Vec<String>,
}

/// Parse a snippet file (JSON with comments). One snippet with several
/// prefixes becomes one entry per prefix.
pub fn parse(text: &str) -> Result<Vec<Snippet>, String> {
    let v: Value = serde_json::from_str(&crate::tasks::strip_jsonc(text.trim_start_matches('\u{feff}'))).map_err(|e| format!("not valid JSON: {e}"))?;
    let obj = v.as_object().ok_or("not a snippet file")?;
    let mut out = Vec::new();
    let lines = |v: Option<&Value>| -> Option<String> {
        match v? {
            Value::String(s) => Some(s.clone()),
            Value::Array(a) => Some(a.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n")),
            _ => None,
        }
    };
    for (name, def) in obj {
        let Some(body) = lines(def.get("body")) else { continue };
        let prefixes: Vec<String> = match def.get("prefix") {
            Some(Value::String(s)) => vec![s.clone()],
            Some(Value::Array(a)) => a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect(),
            _ => Vec::new(),
        };
        let scope: Vec<String> = def.get("scope").and_then(Value::as_str).map(|s| s.split(',').map(|x| x.trim().to_lowercase()).filter(|x| !x.is_empty()).collect()).unwrap_or_default();
        let description = lines(def.get("description")).unwrap_or_default();
        for prefix in prefixes.into_iter().filter(|p| !p.trim().is_empty()) {
            out.push(Snippet { prefix, name: name.clone(), body: body.clone(), description: description.clone(), scope: scope.clone() });
        }
    }
    Ok(out)
}

pub fn load(path: &Path) -> Result<Vec<Snippet>, String> {
    parse(&std::fs::read_to_string(path).map_err(|e| e.to_string())?)
}

/// What snippet variables are resolved against.
#[derive(Default, Clone, Debug)]
pub struct Context {
    /// Full path of the file being edited.
    pub file: Option<std::path::PathBuf>,
    pub workspace: Option<std::path::PathBuf>,
    pub selected_text: String,
    pub current_line: String,
    pub current_word: String,
    /// 0-based line of the caret.
    pub line_index: usize,
    pub clipboard: String,
    /// Line comment token of the language (`//`), and the block pair.
    pub line_comment: String,
    pub block_comment: (String, String),
    /// Local time as `(year, month 1-12, day, hour, minute, second, weekday
    /// 0 = Sunday)` and seconds since the epoch.
    pub now: Option<((i32, u32, u32, u32, u32, u32, u32), u64)>,
}

const MONTHS: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
const DAYS: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];

impl Context {
    /// The value of variable `name`, or `None` if it is not a known one.
    fn value(&self, name: &str) -> Option<String> {
        let file = self.file.as_deref();
        let lossy = |p: Option<&std::ffi::OsStr>| p.map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let ((y, mo, d, h, mi, s, wd), unix) = self.now.unwrap_or(((1970, 1, 1, 0, 0, 0, 4), 0));
        Some(match name {
            "TM_FILENAME" => lossy(file.and_then(Path::file_name)),
            "TM_FILENAME_BASE" => lossy(file.and_then(Path::file_stem)),
            "TM_DIRECTORY" => file.and_then(Path::parent).map(|p| p.display().to_string()).unwrap_or_default(),
            "TM_FILEPATH" => file.map(|p| p.display().to_string()).unwrap_or_default(),
            "RELATIVE_FILEPATH" => match (file, self.workspace.as_deref()) {
                (Some(f), Some(w)) => f.strip_prefix(w).unwrap_or(f).display().to_string(),
                (Some(f), None) => f.display().to_string(),
                _ => String::new(),
            },
            "WORKSPACE_NAME" => lossy(self.workspace.as_deref().and_then(Path::file_name)),
            "WORKSPACE_FOLDER" => self.workspace.as_deref().map(|p| p.display().to_string()).unwrap_or_default(),
            "TM_SELECTED_TEXT" | "SELECTION" => self.selected_text.clone(),
            "TM_CURRENT_LINE" => self.current_line.clone(),
            "TM_CURRENT_WORD" => self.current_word.clone(),
            "TM_LINE_INDEX" => self.line_index.to_string(),
            "TM_LINE_NUMBER" => (self.line_index + 1).to_string(),
            "CLIPBOARD" => self.clipboard.clone(),
            "CURRENT_YEAR" => y.to_string(),
            "CURRENT_YEAR_SHORT" => format!("{:02}", y.rem_euclid(100)),
            "CURRENT_MONTH" => format!("{mo:02}"),
            "CURRENT_MONTH_NAME" => MONTHS[(mo.clamp(1, 12) - 1) as usize].to_string(),
            "CURRENT_MONTH_NAME_SHORT" => MONTHS[(mo.clamp(1, 12) - 1) as usize][..3].to_string(),
            "CURRENT_DATE" => format!("{d:02}"),
            "CURRENT_DAY_NAME" => DAYS[(wd % 7) as usize].to_string(),
            "CURRENT_DAY_NAME_SHORT" => DAYS[(wd % 7) as usize][..3].to_string(),
            "CURRENT_HOUR" => format!("{h:02}"),
            "CURRENT_MINUTE" => format!("{mi:02}"),
            "CURRENT_SECOND" => format!("{s:02}"),
            "CURRENT_SECONDS_UNIX" => unix.to_string(),
            "LINE_COMMENT" => self.line_comment.clone(),
            "BLOCK_COMMENT_START" => self.block_comment.0.clone(),
            "BLOCK_COMMENT_END" => self.block_comment.1.clone(),
            "RANDOM" => format!("{:06}", pseudo_random(unix) % 1_000_000),
            "RANDOM_HEX" => format!("{:06x}", pseudo_random(unix) & 0xff_ffff),
            "UUID" => {
                let (a, b) = (pseudo_random(unix), pseudo_random(unix ^ 0x9e37_79b9_7f4a_7c15));
                format!("{:08x}-{:04x}-4{:03x}-{:04x}-{:012x}", (a >> 32) as u32, (a >> 16) as u16, a & 0xfff, 0x8000 | (b >> 48) & 0x3fff, b & 0xffff_ffff_ffff)
            }
            _ => return None,
        })
    }
}

/// Not for anything secret: a varying number for `$RANDOM` / `$UUID`.
fn pseudo_random(seed: u64) -> u64 {
    use std::hash::{BuildHasher, Hasher};
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u64(seed);
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    h.finish()
}

/// The current local time for `Context::now`.
pub fn local_now() -> Option<((i32, u32, u32, u32, u32, u32, u32), u64)> {
    let unix = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).ok()?.as_secs();
    #[cfg(unix)]
    {
        #[repr(C)]
        struct Tm {
            sec: i32,
            min: i32,
            hour: i32,
            mday: i32,
            mon: i32,
            year: i32,
            wday: i32,
            yday: i32,
            isdst: i32,
            gmtoff: std::ffi::c_long,
            zone: *const std::ffi::c_char,
        }
        unsafe extern "C" {
            fn localtime_r(t: *const i64, out: *mut Tm) -> *mut Tm;
        }
        let t = unix as i64;
        let mut tm = std::mem::MaybeUninit::<Tm>::zeroed();
        // SAFETY: `localtime_r` fills the struct we own; `time_t` is 64-bit
        // on the 64-bit Unix targets this builds for.
        let ok = unsafe { !localtime_r(&t, tm.as_mut_ptr()).is_null() };
        if ok {
            let tm = unsafe { tm.assume_init() };
            return Some(((tm.year + 1900, tm.mon as u32 + 1, tm.mday as u32, tm.hour as u32, tm.min as u32, tm.sec as u32, tm.wday as u32), unix));
        }
    }
    // UTC, from the day count (civil-from-days).
    let days = (unix / 86_400) as i64;
    let rem = unix % 86_400;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = (yoe + era * 400 + i64::from(m <= 2)) as i32;
    Some(((y, m, d, (rem / 3600) as u32, (rem % 3600 / 60) as u32, (rem % 60) as u32, ((days + 4).rem_euclid(7)) as u32), unix))
}

/// Make `text` safe to appear literally in snippet syntax.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if matches!(c, '$' | '}' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

fn is_var_start(c: char) -> bool {
    c.is_ascii_alphabetic() || c == '_'
}

/// Apply a snippet transform (`/regex/format/flags`, without the leading
/// slash) to `value`. `None` when it can't be parsed or compiled.
fn transform(value: &str, spec: &str) -> Option<String> {
    // Split on unescaped `/`: regex, format, flags.
    let mut parts: Vec<String> = vec![String::new()];
    let mut chars = spec.chars().peekable();
    let mut depth = 0i32;
    while let Some(c) = chars.next() {
        match c {
            '\\' => {
                let next = chars.next()?;
                // `\/` is a literal slash in either part; other escapes stay.
                if next != '/' {
                    parts.last_mut()?.push('\\');
                }
                parts.last_mut()?.push(next);
            }
            // A `/` inside `${1:/upcase}` belongs to the format.
            '{' => {
                depth += 1;
                parts.last_mut()?.push(c);
            }
            '}' => {
                depth -= 1;
                parts.last_mut()?.push(c);
            }
            '/' if depth <= 0 && parts.len() < 3 => parts.push(String::new()),
            c => parts.last_mut()?.push(c),
        }
    }
    if parts.len() < 2 {
        return None;
    }
    let flags = parts.get(2).map(String::as_str).unwrap_or("");
    let re = regex::RegexBuilder::new(&parts[0]).case_insensitive(flags.contains('i')).build().ok()?;
    let format = &parts[1];
    let apply = |caps: &regex::Captures| -> String {
        let mut out = String::new();
        let f: Vec<char> = format.chars().collect();
        let mut i = 0;
        let group = |n: usize| caps.get(n).map(|m| m.as_str()).unwrap_or("");
        while i < f.len() {
            if f[i] == '$' && i + 1 < f.len() && f[i + 1].is_ascii_digit() {
                out.push_str(group(f[i + 1].to_digit(10).unwrap_or(0) as usize));
                i += 2;
            } else if f[i] == '$' && i + 1 < f.len() && f[i + 1] == '{' {
                let end = f[i..].iter().position(|c| *c == '}').map(|e| i + e);
                let Some(end) = end else {
                    out.push(f[i]);
                    i += 1;
                    continue;
                };
                let inner: String = f[i + 2..end].iter().collect();
                let digits: String = inner.chars().take_while(char::is_ascii_digit).collect();
                let g = group(digits.parse().unwrap_or(0));
                let rest = &inner[digits.len()..];
                out.push_str(&match rest {
                    ":/upcase" => g.to_uppercase(),
                    ":/downcase" => g.to_lowercase(),
                    ":/capitalize" => {
                        let mut c = g.chars();
                        c.next().map(|h| h.to_uppercase().collect::<String>() + c.as_str()).unwrap_or_default()
                    }
                    ":/pascalcase" | ":/camelcase" => {
                        let mut s = String::new();
                        for (k, w) in g.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).enumerate() {
                            let mut c = w.chars();
                            let head = c.next().unwrap_or(' ');
                            if k == 0 && rest == ":/camelcase" {
                                s.extend(head.to_lowercase());
                            } else {
                                s.extend(head.to_uppercase());
                            }
                            s.push_str(c.as_str());
                        }
                        s
                    }
                    // `${1:+if}` / `${1:-else}` / `${1:else}`
                    r if r.starts_with(":+") => {
                        if g.is_empty() { String::new() } else { r[2..].to_string() }
                    }
                    r if r.starts_with(":-") => {
                        if g.is_empty() { r[2..].to_string() } else { g.to_string() }
                    }
                    r if r.starts_with(':') => {
                        if g.is_empty() { r[1..].to_string() } else { g.to_string() }
                    }
                    _ => g.to_string(),
                });
                i = end + 1;
            } else if f[i] == '\\' && i + 1 < f.len() {
                out.push(f[i + 1]);
                i += 2;
            } else {
                out.push(f[i]);
                i += 1;
            }
        }
        out
    };
    Some(if flags.contains('g') { re.replace_all(value, |c: &regex::Captures| apply(c)).into_owned() } else { re.replace(value, |c: &regex::Captures| apply(c)).into_owned() })
}

/// Substitute the variables in a snippet body. Tab stops and placeholders
/// (`$1`, `${1:x}`) are left for the snippet inserter; a transform on a tab
/// stop (`${1/…/…/}`) becomes the plain stop.
pub fn resolve(body: &str, ctx: &Context) -> String {
    let c: Vec<char> = body.chars().collect();
    let mut out = String::with_capacity(body.len());
    let mut i = 0;
    while i < c.len() {
        if c[i] == '\\' && i + 1 < c.len() {
            out.push(c[i]);
            out.push(c[i + 1]);
            i += 2;
        } else if c[i] == '$' && i + 1 < c.len() && is_var_start(c[i + 1]) {
            let mut j = i + 1;
            while j < c.len() && (c[j].is_ascii_alphanumeric() || c[j] == '_') {
                j += 1;
            }
            let name: String = c[i + 1..j].iter().collect();
            match ctx.value(&name) {
                Some(v) => out.push_str(&escape(&v)),
                // An unknown variable shows as its own name, as in VS Code.
                None => out.push_str(&name),
            }
            i = j;
        } else if c[i] == '$' && i + 1 < c.len() && c[i + 1] == '{' {
            // Find the matching brace.
            let mut depth = 0;
            let mut end = None;
            let mut k = i + 1;
            while k < c.len() {
                match c[k] {
                    '\\' => k += 1,
                    '{' => depth += 1,
                    '}' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(k);
                            break;
                        }
                    }
                    _ => {}
                }
                k += 1;
            }
            let Some(end) = end else {
                out.push(c[i]);
                i += 1;
                continue;
            };
            let inner: String = c[i + 2..end].iter().collect();
            let head: String = inner.chars().take_while(|ch| ch.is_ascii_alphanumeric() || *ch == '_').collect();
            let rest = &inner[head.len()..];
            if head.chars().next().is_some_and(is_var_start) {
                let known = ctx.value(&head);
                if let Some(spec) = rest.strip_prefix('/') {
                    let v = known.unwrap_or_default();
                    out.push_str(&escape(&transform(&v, spec).unwrap_or(v)));
                } else if let Some(default) = rest.strip_prefix(':') {
                    match known.filter(|v| !v.is_empty()) {
                        Some(v) => out.push_str(&escape(&v)),
                        // The default may hold placeholders and variables.
                        None => out.push_str(&resolve(default, ctx)),
                    }
                } else {
                    match known {
                        Some(v) => out.push_str(&escape(&v)),
                        None => out.push_str(&head),
                    }
                }
            } else if !head.is_empty() && rest.starts_with('/') {
                // A transformed mirror of a tab stop: keep the stop.
                out.push_str(&format!("${{{head}}}"));
            } else if let Some(default) = rest.strip_prefix(':') {
                // `${1:default}`: variables may hide inside the default.
                out.push_str(&format!("${{{head}:{}}}", resolve(default, ctx)));
            } else {
                out.push_str(&format!("${{{inner}}}"));
            }
            i = end + 1;
        } else {
            out.push(c[i]);
            i += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx() -> Context {
        Context {
            file: Some("/proj/src/user-card.tsx".into()),
            workspace: Some("/proj".into()),
            selected_text: "picked".into(),
            clipboard: "$5 off".into(),
            line_comment: "//".into(),
            now: Some(((2026, 3, 7, 9, 5, 2, 6), 1_772_874_302)),
            ..Default::default()
        }
    }

    #[test]
    fn files_parse_with_comments_arrays_and_several_prefixes() {
        let s = parse(
            r#"{
            // React
            "Arrow component": { "prefix": ["rafce", "rafc"], "body": ["const $1 = () => {", "\treturn <div>$0</div>", "}"], "description": "Arrow function component" },
            "Log": { "prefix": "clg", "body": "console.log($1)", "scope": "javascript, TypeScript" },
            "No body": { "prefix": "x" },
            "No prefix": { "body": "y" },
        }"#,
        )
        .unwrap();
        assert_eq!(s.len(), 3);
        let rafce = s.iter().find(|x| x.prefix == "rafce").unwrap();
        assert_eq!(rafce.body, "const $1 = () => {\n\treturn <div>$0</div>\n}");
        assert_eq!(rafce.description, "Arrow function component");
        let clg = s.iter().find(|x| x.prefix == "clg").unwrap();
        assert_eq!(clg.scope, vec!["javascript", "typescript"]);
        assert!(parse("[1, 2]").is_err());
    }

    #[test]
    fn variables_are_substituted_and_placeholders_left_alone() {
        let c = ctx();
        assert_eq!(resolve("export default $TM_FILENAME_BASE", &c), "export default user-card");
        assert_eq!(resolve("// ${TM_FILENAME} in ${WORKSPACE_NAME}: $RELATIVE_FILEPATH", &c), "// user-card.tsx in proj: src/user-card.tsx");
        assert_eq!(resolve("const [$1, set${2:x}] = useState($0)", &c), "const [$1, set${2:x}] = useState($0)");
        assert_eq!(resolve("$CURRENT_YEAR-$CURRENT_MONTH-$CURRENT_DATE $CURRENT_HOUR:$CURRENT_MINUTE ${CURRENT_DAY_NAME_SHORT} $CURRENT_MONTH_NAME", &c), "2026-03-07 09:05 Sat March");
        assert_eq!(resolve("$LINE_COMMENT TODO", &c), "// TODO");
        // A substituted value can't be mistaken for snippet syntax.
        assert_eq!(resolve("$CLIPBOARD", &c), "\\$5 off");
        // Escaped dollars stay escaped; unknown variables show their name.
        assert_eq!(resolve("\\$TM_FILENAME $NOT_A_VAR", &c), "\\$TM_FILENAME NOT_A_VAR");
    }

    #[test]
    fn defaults_and_nested_placeholders() {
        let c = ctx();
        // Variable with a value ignores its default; an empty one uses it.
        assert_eq!(resolve("${TM_SELECTED_TEXT:nothing}", &c), "picked");
        assert_eq!(resolve("${TM_CURRENT_WORD:fallback $1}", &c), "fallback $1");
        // A variable as a placeholder's default.
        assert_eq!(resolve("function ${1:${TM_FILENAME_BASE}}() {}", &c), "function ${1:user-card}() {}");
        assert_eq!(resolve("${1|one,two|} ${2}", &c), "${1|one,two|} ${2}");
    }

    #[test]
    fn transforms_reshape_a_variable() {
        let c = ctx();
        assert_eq!(resolve("${TM_FILENAME_BASE/(.*)/${1:/upcase}/}", &c), "USER-CARD");
        assert_eq!(resolve("${TM_FILENAME_BASE/(.*)/${1:/pascalcase}/}", &c), "UserCard");
        assert_eq!(resolve("${TM_FILENAME_BASE/(.*)/${1:/camelcase}/}", &c), "userCard");
        assert_eq!(resolve("${TM_FILENAME/\\.tsx$//}", &c), "user-card");
        assert_eq!(resolve("${TM_FILENAME_BASE/-/_/g}", &c), "user_card");
        assert_eq!(resolve("${TM_FILENAME_BASE/^(.)(.*)$/${1:/upcase}$2/}", &c), "User-card");
        // A regex this engine can't compile leaves the value as it is.
        assert_eq!(resolve("${TM_FILENAME_BASE/(?<=x)y/z/}", &c), "user-card");
        // A transform on a tab stop keeps the stop.
        assert_eq!(resolve("set${1/(.*)/${1:/capitalize}/}", &c), "set${1}");
    }

    #[test]
    fn local_time_is_plausible() {
        let ((y, m, d, h, mi, s, wd), unix) = local_now().unwrap();
        assert!(y >= 2025 && (1..=12).contains(&m) && (1..=31).contains(&d) && h < 24 && mi < 60 && s < 61 && wd < 7);
        assert!(unix > 1_700_000_000);
    }
}
