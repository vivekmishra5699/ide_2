//! Web development support that isn't a language server of its own.
//!
//! * What kind of web project the workspace is (`WebProject::detect`): which
//!   tools it uses decides which add-on servers run next to a file's main
//!   one — ESLint where the project has an ESLint config and ESLint
//!   installed, Tailwind CSS where it depends on Tailwind, Emmet in markup
//!   and stylesheets, and the TypeScript server for Vue files.
//! * The settings and `initializationOptions` each web server expects
//!   (`server_setup`). Several only work when given them: ESLint reads all
//!   of its configuration from `workspace/configuration`, the JSON server
//!   doesn't validate at all without `json.validate.enable`, Astro needs the
//!   TypeScript SDK's path.
//! * Dev-server URLs in terminal output (`find_local_url`).
//! * Live preview: a small static file server with live reload for plain
//!   HTML/CSS/JS sites (`PreviewServer`).
//! * Tag auto-closing for HTML-like files (`html_close_tag`,
//!   `html_close_on_slash`).

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use serde_json::{json, Value};

/// What the workspace uses, read from its `package.json` files and config
/// files. Cheap to compute; refreshed when the workspace changes.
#[derive(Debug, Clone, Default)]
pub struct WebProject {
    pub root: PathBuf,
    /// Directories with a `package.json`: the root and the packages of a
    /// monorepo (one level under the root or under `packages/`, `apps/`…).
    pub package_dirs: Vec<PathBuf>,
    /// Dependency names across those `package.json` files.
    pub deps: BTreeSet<String>,
    /// An ESLint config exists and ESLint is installed.
    pub eslint: bool,
    /// The config is a flat one (`eslint.config.*`).
    pub eslint_flat: bool,
    pub tailwind: bool,
    pub vue: bool,
    pub svelte: bool,
    pub astro: bool,
    pub prettier: bool,
    /// The project's own TypeScript (`node_modules/typescript/lib`), when it
    /// is a version the TypeScript server can drive.
    pub ts_lib: Option<PathBuf>,
    /// The project's own native TypeScript (7 and later: a Go program that
    /// speaks LSP itself, `tsc --lsp --stdio`), when it has one.
    pub ts_native: Option<PathBuf>,
    /// A `tsconfig.json` sits in the root or a package: a TypeScript
    /// project, which doesn't use automatic type acquisition (tsserver
    /// turns it on only for `jsconfig.json` and loose files).
    pub tsconfig: bool,
}

/// The native TypeScript binary inside `node_modules` (TypeScript 7 ships it
/// in a per-platform package next to `typescript`).
pub fn native_ts_in(node_modules: &Path) -> Option<PathBuf> {
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let os = if cfg!(target_os = "macos") { "darwin" } else { "linux" };
    let rel = Path::new("@typescript").join(format!("typescript-{os}-{arch}")).join("lib").join("tsc");
    let bin = node_modules.join(&rel);
    if bin.is_file() {
        return Some(bin);
    }
    // pnpm keeps it next to the real `typescript` folder, not hoisted.
    let real = std::fs::canonicalize(node_modules.join("typescript")).ok()?;
    let bin = real.parent()?.join(rel);
    bin.is_file().then_some(bin)
}

const ESLINT_FLAT: &[&str] = &["eslint.config.js", "eslint.config.mjs", "eslint.config.cjs", "eslint.config.ts", "eslint.config.mts", "eslint.config.cts"];
const ESLINT_LEGACY: &[&str] = &[".eslintrc", ".eslintrc.js", ".eslintrc.cjs", ".eslintrc.json", ".eslintrc.yaml", ".eslintrc.yml"];
const TAILWIND_CONFIGS: &[&str] = &["tailwind.config.js", "tailwind.config.cjs", "tailwind.config.mjs", "tailwind.config.ts", "tailwind.config.mts"];
const TAILWIND_DEPS: &[&str] = &["tailwindcss", "@tailwindcss/vite", "@tailwindcss/postcss", "@tailwindcss/cli", "bun-plugin-tailwind", "@nuxtjs/tailwindcss", "@astrojs/tailwind"];

impl WebProject {
    pub fn detect(root: &Path) -> WebProject {
        let mut p = WebProject { root: root.to_path_buf(), ..Default::default() };
        let mut candidates = vec![root.to_path_buf()];
        let push_children = |dir: &Path, out: &mut Vec<PathBuf>| {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            let mut kids: Vec<PathBuf> = rd
                .flatten()
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .filter(|d| {
                    let n = d.file_name().and_then(|n| n.to_str()).unwrap_or("");
                    !n.starts_with('.') && !matches!(n, "node_modules" | "target" | "dist" | "build" | "vendor")
                })
                .collect();
            kids.sort();
            out.extend(kids.into_iter().take(64));
        };
        push_children(root, &mut candidates);
        for group in ["packages", "apps", "libs", "services", "examples"] {
            let d = root.join(group);
            if d.is_dir() {
                push_children(&d, &mut candidates);
            }
        }
        for dir in candidates {
            let pj = dir.join("package.json");
            let Ok(text) = std::fs::read_to_string(&pj) else { continue };
            let Ok(v) = serde_json::from_str::<Value>(&text) else { continue };
            for field in ["dependencies", "devDependencies", "peerDependencies", "optionalDependencies"] {
                if let Some(o) = v.get(field).and_then(Value::as_object) {
                    p.deps.extend(o.keys().cloned());
                }
            }
            let flat = ESLINT_FLAT.iter().any(|f| dir.join(f).is_file());
            let legacy = ESLINT_LEGACY.iter().any(|f| dir.join(f).is_file()) || v.get("eslintConfig").is_some();
            if (flat || legacy) && has_module(&dir, root, "eslint") {
                p.eslint = true;
                p.eslint_flat |= flat;
            }
            if TAILWIND_CONFIGS.iter().any(|f| dir.join(f).is_file()) {
                p.tailwind = true;
            }
            if p.ts_lib.is_none() {
                p.ts_lib = usable_ts_lib(&dir.join("node_modules").join("typescript").join("lib"));
            }
            if p.ts_native.is_none() {
                p.ts_native = native_ts_in(&dir.join("node_modules"));
            }
            // (One that asks for type acquisition explicitly gets it.)
            p.tsconfig |= std::fs::read_to_string(dir.join("tsconfig.json")).is_ok_and(|t| !t.contains("typeAcquisition"));
            if [".prettierrc", ".prettierrc.json", ".prettierrc.js", ".prettierrc.cjs", ".prettierrc.mjs", ".prettierrc.yaml", ".prettierrc.yml", "prettier.config.js", "prettier.config.mjs", "prettier.config.cjs"]
                .iter()
                .any(|f| dir.join(f).is_file())
                || v.get("prettier").is_some()
            {
                p.prettier = true;
            }
            p.package_dirs.push(dir);
        }
        // ESLint config at the root of a monorepo whose packages carry
        // ESLint itself (or the other way round) still counts.
        if !p.eslint && ESLINT_FLAT.iter().chain(ESLINT_LEGACY).any(|f| root.join(f).is_file()) && p.package_dirs.iter().any(|d| has_module(d, root, "eslint")) {
            p.eslint = true;
            p.eslint_flat = ESLINT_FLAT.iter().any(|f| root.join(f).is_file());
        }
        // (A TypeScript project needs no package.json.)
        p.tsconfig |= std::fs::read_to_string(root.join("tsconfig.json")).is_ok_and(|t| !t.contains("typeAcquisition"));
        p.tailwind |= TAILWIND_DEPS.iter().any(|d| p.deps.contains(*d));
        p.vue = p.deps.contains("vue") || p.deps.contains("nuxt");
        p.svelte = p.deps.contains("svelte");
        p.astro = p.deps.contains("astro");
        p.prettier |= p.deps.contains("prettier");
        p
    }

}

/// `name` is installed in `dir`'s `node_modules` or one above it (up to
/// `root`'s parent, for hoisted monorepo installs).
fn has_module(dir: &Path, root: &Path, name: &str) -> bool {
    let stop = root.parent();
    let mut d = Some(dir);
    while let Some(x) = d {
        if x.join("node_modules").join(name).join("package.json").is_file() {
            return true;
        }
        if Some(x) == stop {
            break;
        }
        d = x.parent();
    }
    false
}

/// `lib` when it holds a TypeScript the server can drive: TypeScript 7 (the
/// native compiler) ships no `tsserver.js`.
fn usable_ts_lib(lib: &Path) -> Option<PathBuf> {
    lib.join("tsserver.js").is_file().then(|| lib.to_path_buf())
}

/// File types that get Emmet abbreviations.
fn emmet_ext(ext: &str) -> bool {
    matches!(ext, "html" | "htm" | "css" | "scss" | "less" | "jsx" | "tsx" | "vue" | "svelte" | "astro")
}

fn js_like_ext(ext: &str) -> bool {
    matches!(ext, "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" | "vue" | "svelte" | "astro")
}

fn tailwind_ext(ext: &str) -> bool {
    matches!(ext, "html" | "htm" | "css" | "scss" | "less" | "js" | "jsx" | "ts" | "tsx" | "vue" | "svelte" | "astro" | "mdx")
}

/// Which toggles the add-on servers follow.
#[derive(Debug, Clone, Copy)]
pub struct AddonPrefs {
    pub eslint: bool,
    pub tailwind: bool,
    pub emmet: bool,
}

/// Servers that run next to `path`'s main server, in this project.
pub fn addon_servers(path: &Path, project: &WebProject, prefs: AddonPrefs) -> Vec<&'static str> {
    let Some(ext) = path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()) else { return Vec::new() };
    let mut v = Vec::new();
    // Vue's own server covers templates and styles; the TypeScript server
    // (with the Vue plugin) covers the script blocks.
    if ext == "vue" {
        v.push("typescript");
    }
    if prefs.eslint && project.eslint && js_like_ext(&ext) {
        v.push("eslint");
    }
    if prefs.tailwind && project.tailwind && tailwind_ext(&ext) {
        v.push("tailwindcss");
    }
    if prefs.emmet && emmet_ext(&ext) {
        v.push("emmet");
    }
    v
}

/// How to start one server.
#[derive(Debug, Clone, Default)]
pub struct ServerSetup {
    pub init_options: Option<Value>,
    /// Answers `workspace/configuration`; also pushed with
    /// `workspace/didChangeConfiguration` when `push_settings` is set.
    pub settings: Value,
    pub push_settings: bool,
    /// npm packages that must sit in the IDE's install next to the server
    /// (the Vue TypeScript plugin).
    pub extra_npm: Vec<String>,
    /// Run this program instead of the registry's command (the native
    /// TypeScript server under the `typescript` key).
    pub program: Option<ServerProgram>,
    /// Environment for the server: `NODE_OPTIONS` for one that runs on
    /// Node.js (passed on to the Node processes it starts: tsserver), added
    /// to the user's own; `GOGC` for the native TypeScript server.
    pub env: Vec<(String, String)>,
}

/// V8's young generation, capped: Node's default lets each language server
/// keep tens of MB of nursery it rarely needs. Measured on tsserver: about
/// a fifth less memory (522 → 419 MB on a 600-module project, 306 → 220 MB
/// on a small one), project load time unchanged.
pub const NODE_COMPACT: &str = "--max-semi-space-size=8";
/// The native TypeScript server (Go) collects garbage at 50 % heap growth
/// instead of 100 %: 355 → 293 MB after 60 completions on a 600-module
/// project, completion times unchanged (median 5–14 ms either way).
pub const GO_COMPACT: &str = "50";

/// A server started from a known path rather than the registry's command.
#[derive(Debug, Clone)]
pub struct ServerProgram {
    /// Shown in the status bar and the Resource Meter.
    pub name: String,
    pub path: PathBuf,
    pub args: Vec<String>,
    /// npm packages that put `path` in the IDE's own install when it is
    /// missing (empty: the project's own copy, nothing to install).
    pub install: Vec<String>,
}

/// Which TypeScript server to run for `project` (setting
/// `typescript_server`): the native one (TypeScript 7, a single Go process,
/// about a fifth of the memory) or tsserver behind
/// typescript-language-server (three Node processes; the only one with
/// refactorings and the Vue / Svelte plugins). `auto`: native when the
/// project's own TypeScript is 7 or later — tsserver cannot load that
/// version and would run the IDE's TypeScript 6 against it instead.
pub fn ts_native_program(choice: &str, project: &WebProject, managed_npm: &Path) -> Option<ServerProgram> {
    let plugins = project.vue || project.svelte;
    let own = project.ts_native.clone().filter(|_| project.ts_lib.is_none());
    let path = match choice {
        "tsserver" => return None,
        "native" => own.or_else(|| project.ts_native.clone()),
        _ if plugins => return None,
        _ => Some(own?),
    };
    let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
    let os = if cfg!(target_os = "macos") { "darwin" } else { "linux" };
    let (path, install) = match path {
        Some(p) => (p, Vec::new()),
        None => (
            managed_npm.join("node_modules").join("@typescript").join(format!("typescript-{os}-{arch}")).join("lib").join("tsc"),
            vec![format!("@typescript/typescript-{os}-{arch}@^7.0.2")],
        ),
    };
    Some(ServerProgram { name: "TypeScript (native)".into(), path, args: vec!["--lsp".into(), "--stdio".into()], install })
}

/// `settings`/`initializationOptions` for server `key` in this project.
/// `managed_npm` is the IDE's own npm install (where it puts servers and
/// plugins it installed itself).
pub fn server_setup(key: &str, project: &WebProject, managed_npm: &Path, prefs: &crate::settings::Settings) -> ServerSetup {
    let mut s = server_setup_for(key, project, managed_npm, prefs);
    if prefs.lsp_node_compact {
        s.env.push(if s.program.is_some() { ("GOGC".into(), GO_COMPACT.into()) } else { ("NODE_OPTIONS".into(), NODE_COMPACT.into()) });
    }
    s
}

fn server_setup_for(key: &str, project: &WebProject, managed_npm: &Path, prefs: &crate::settings::Settings) -> ServerSetup {
    let root = &project.root;
    let root_uri = crate::lsp::path_to_file_uri(root);
    let root_name = root.file_name().and_then(|n| n.to_str()).unwrap_or("workspace").to_string();
    // The TypeScript SDK: the project's own, else the copy the IDE installed.
    let tsdk = project
        .ts_lib
        .clone()
        .or_else(|| usable_ts_lib(&managed_npm.join("node_modules").join("typescript").join("lib")))
        .map(|p| p.to_string_lossy().into_owned());
    match key {
        "typescript" => {
            if let Some(program) = ts_native_program(&prefs.typescript_server, project, managed_npm) {
                // VS Code's setting names (the native server reads these,
                // under `js/ts`, `typescript` and `javascript`).
                let lang = json!({
                    "inlayHints": {
                        "parameterNames": { "enabled": "literals", "suppressWhenArgumentMatchesName": true },
                        "parameterTypes": { "enabled": false },
                        "variableTypes": { "enabled": true, "suppressWhenTypeMatchesName": true },
                        "propertyDeclarationTypes": { "enabled": true },
                        "functionLikeReturnTypes": { "enabled": true },
                        "enumMemberValues": { "enabled": true },
                    },
                    "suggest": { "completeFunctionCalls": false, "autoImports": true, "includeCompletionsForImportStatements": true },
                    "preferences": { "importModuleSpecifier": "shortest", "jsxAttributeCompletionStyle": "auto", "organizeImports": { "caseSensitivity": "auto" } },
                });
                return ServerSetup { settings: json!({ "js/ts": lang, "typescript": lang, "javascript": lang }), push_settings: true, program: Some(program), ..Default::default() };
            }
            let inlay = json!({
                "includeInlayParameterNameHints": "literals",
                "includeInlayParameterNameHintsWhenArgumentMatchesName": false,
                "includeInlayFunctionParameterTypeHints": false,
                "includeInlayVariableTypeHints": true,
                "includeInlayVariableTypeHintsWhenTypeMatchesName": false,
                "includeInlayPropertyDeclarationTypeHints": true,
                "includeInlayFunctionLikeReturnTypeHints": true,
                "includeInlayEnumMemberValueHints": true,
            });
            let mut init = json!({
                "hostInfo": "ide2",
                "preferences": {
                    "includeCompletionsForModuleExports": true,
                    "includeCompletionsForImportStatements": true,
                    "includeCompletionsWithSnippetText": true,
                    "includeCompletionsWithInsertText": true,
                    "includeAutomaticOptionalChainCompletions": true,
                    "includeCompletionsWithClassMemberSnippets": true,
                    "includeCompletionsWithObjectLiteralMethodSnippets": true,
                    "useLabelDetailsInCompletionEntries": true,
                    "allowIncompleteCompletions": true,
                    "importModuleSpecifierPreference": "shortest",
                    "jsxAttributeCompletionStyle": "auto",
                    "providePrefixAndSuffixTextForRename": true,
                    "allowRenameOfImportPath": true,
                    "organizeImportsIgnoreCase": "auto",
                },
            });
            if let Some(lib) = &project.ts_lib {
                init["tsserver"] = json!({ "path": lib.join("tsserver.js").to_string_lossy() });
            }
            // The separate syntax server (a second tsserver, ~200 MB) only
            // answers while the project loads; without it those requests
            // wait for the project (see `ts_syntax_server`).
            init["tsserver"]["useSyntaxServer"] = json!(if prefs.ts_syntax_server { "auto" } else { "never" });
            // Type acquisition (a third Node process, ~70 MB) only serves
            // JavaScript projects: a tsconfig.json project never uses it.
            if project.tsconfig || !prefs.ts_type_acquisition {
                init["disableAutomaticTypingAcquisition"] = json!(true);
            }
            let mut extra = Vec::new();
            if project.vue {
                // The Vue plugin teaches tsserver `.vue` files; it is found
                // under `location/node_modules`.
                init["plugins"] = json!([{
                    "name": "@vue/typescript-plugin",
                    "location": managed_npm.to_string_lossy(),
                    "languages": ["vue"],
                }]);
                extra.push("@vue/typescript-plugin".to_string());
            }
            if project.svelte {
                init["plugins"] = {
                    let mut list = init.get("plugins").and_then(Value::as_array).cloned().unwrap_or_default();
                    list.push(json!({ "name": "typescript-svelte-plugin", "location": managed_npm.to_string_lossy(), "languages": ["svelte"] }));
                    Value::Array(list)
                };
                extra.push("typescript-svelte-plugin".to_string());
            }
            ServerSetup {
                init_options: Some(init),
                settings: json!({
                    "typescript": { "inlayHints": inlay, "suggest": { "completeFunctionCalls": false } },
                    "javascript": { "inlayHints": inlay, "suggest": { "completeFunctionCalls": false } },
                    "completions": { "completeFunctionCalls": false },
                }),
                push_settings: true,
                extra_npm: extra,
                ..Default::default()
            }
        }
        "eslint" => ServerSetup {
            init_options: None,
            // ESLint asks for section "" and expects exactly this object
            // (what VS Code's ESLint extension sends).
            settings: json!({
                "validate": "on",
                "packageManager": "npm",
                "useESLintClass": false,
                "useFlatConfig": if project.eslint_flat { Value::Bool(true) } else { Value::Null },
                "experimental": { "useFlatConfig": false },
                "codeAction": {
                    "disableRuleComment": { "enable": true, "location": "separateLine", "commentStyle": "line" },
                    "showDocumentation": { "enable": true },
                },
                "codeActionOnSave": { "enable": false, "mode": "all" },
                "format": false,
                "quiet": false,
                "onIgnoredFiles": "off",
                "options": {},
                "rulesCustomizations": [],
                "run": "onType",
                "problems": { "shortenToSingleLine": false },
                "nodePath": Value::Null,
                "workingDirectory": { "mode": "auto" },
                "workspaceFolder": { "uri": root_uri, "name": root_name },
                "timeBudget": { "onValidation": { "warn": 4000, "error": 8000 }, "onFixes": { "warn": 3000, "error": 6000 } },
            }),
            push_settings: false,
            // The ESLint server in vscode-langservers-extracted 4.10 is
            // compiled against core-js modules that core-js ≥ 3.4x no longer
            // ships; without this it dies on start ("Cannot find module
            // core-js/modules/es.array.slice.js").
            extra_npm: vec!["core-js@3.38.1".to_string()],
            ..Default::default()
        },
        "tailwindcss" => ServerSetup {
            init_options: Some(json!({ "userLanguages": { "astro": "html", "svelte": "html", "vue": "html", "mdx": "markdown" } })),
            settings: json!({
                "editor": { "tabSize": 2, "insertSpaces": true },
                "tailwindCSS": {
                    "emmetCompletions": false,
                    "includeLanguages": { "astro": "html", "svelte": "html", "vue": "html", "mdx": "markdown" },
                    "classAttributes": ["class", "className", "class:list", "classList", "ngClass", ":class"],
                    "classFunctions": ["cva", "cx", "clsx", "cn", "tw", "twMerge"],
                    "validate": true,
                    "hovers": true,
                    "suggestions": true,
                    "codeActions": true,
                    "colorDecorators": true,
                    "showPixelEquivalents": true,
                    "rootFontSize": 16,
                    "lint": {
                        "cssConflict": "warning",
                        "invalidApply": "error",
                        "invalidScreen": "error",
                        "invalidVariant": "error",
                        "invalidConfigPath": "error",
                        "invalidTailwindDirective": "error",
                        "invalidSourceDirective": "error",
                        "recommendedVariantOrder": "warning",
                        "usedBlocklistedClass": "warning",
                        "suggestCanonicalClasses": "warning",
                    },
                    "experimental": { "classRegex": [] },
                    "files": { "exclude": ["**/.git/**", "**/node_modules/**", "**/.hg/**", "**/.svn/**"] },
                },
            }),
            push_settings: true,
            extra_npm: Vec::new(),
            ..Default::default()
        },
        "emmet" => ServerSetup {
            init_options: Some(json!({
                "showExpandedAbbreviation": "always",
                "showAbbreviationSuggestions": true,
                "showSuggestionsAsSnippets": false,
                "preferences": {},
                "syntaxProfiles": {},
                "variables": {},
                "excludeLanguages": [],
            })),
            settings: Value::Null,
            push_settings: false,
            extra_npm: Vec::new(),
            ..Default::default()
        },
        "css" => {
            // Tailwind's at-rules (`@tailwind`, `@apply`, `@theme`) are not
            // CSS; don't flag every one of them.
            let unknown = if project.tailwind { "ignore" } else { "warning" };
            let lang = json!({ "validate": true, "lint": { "unknownAtRules": unknown }, "completion": { "triggerPropertyValueCompletion": true, "completePropertyWithSemicolon": true } });
            ServerSetup { init_options: Some(json!({ "provideFormatter": true })), settings: json!({ "css": lang, "scss": lang, "less": lang }), push_settings: true, extra_npm: Vec::new(), ..Default::default() }
        }
        "html" => ServerSetup {
            init_options: Some(json!({ "provideFormatter": true, "embeddedLanguages": { "css": true, "javascript": true }, "configurationSection": ["html", "css", "javascript"] })),
            settings: json!({
                "html": {
                    "validate": { "scripts": true, "styles": true },
                    "suggest": { "html5": true },
                    "hover": { "documentation": true, "references": true },
                    "autoClosingTags": true,
                    "format": { "enable": true, "wrapLineLength": 120, "indentInnerHtml": false, "preserveNewLines": true },
                },
                "css": { "validate": true },
                "javascript": { "validate": { "enable": true } },
            }),
            push_settings: true,
            extra_npm: Vec::new(),
            ..Default::default()
        },
        "json" => ServerSetup {
            init_options: Some(json!({ "provideFormatter": true })),
            settings: json!({
                "json": {
                    "validate": { "enable": true },
                    "format": { "enable": true },
                    "keepLines": { "enable": false },
                    "schemas": json_schemas(),
                },
                "http": { "proxyStrictSSL": true },
            }),
            push_settings: true,
            extra_npm: Vec::new(),
            ..Default::default()
        },
        "astro" => ServerSetup {
            init_options: Some(json!({ "typescript": { "tsdk": tsdk } })),
            settings: Value::Null,
            push_settings: false,
            extra_npm: Vec::new(),
            ..Default::default()
        },
        "vue" => ServerSetup {
            init_options: Some(json!({ "typescript": { "tsdk": tsdk }, "vue": { "hybridMode": true } })),
            settings: json!({ "vue": { "inlayHints": { "missingProps": true, "inlineHandlerLeading": false, "optionsWrapper": false } } }),
            push_settings: false,
            extra_npm: Vec::new(),
            ..Default::default()
        },
        "svelte" => {
            let cfg = json!({
                "svelte": { "plugin": { "svelte": { "compilerWarnings": {}, "format": { "enable": true } }, "css": { "enable": true }, "html": { "enable": true }, "typescript": { "enable": true } } },
                "typescript": {},
                "javascript": {},
                "prettier": {},
                "emmet": {},
                "css": {},
                "html": {},
            });
            ServerSetup { init_options: Some(json!({ "configuration": cfg.clone(), "dontFilterIncompleteCompletions": true })), settings: cfg, push_settings: true, extra_npm: Vec::new(), ..Default::default() }
        }
        // Pyright: the project's virtualenv, or every third-party import is
        // "could not be resolved".
        "python" => {
            let venv = crate::tools::venv_bin(root, None, "python");
            // Open files only (Pylance's default): checking every file of
            // the workspace costs memory with its size (542 → 134 MB on a
            // 400-module project); setting `python_diagnostics`.
            let mode = if prefs.python_diagnostics == "workspace" { "workspace" } else { "openFilesOnly" };
            let mut python = json!({ "analysis": { "autoSearchPaths": true, "useLibraryCodeForTypes": true, "diagnosticMode": mode, "typeCheckingMode": "standard" } });
            if let Some(py) = &venv {
                python["pythonPath"] = json!(py.to_string_lossy());
                if let Some(env) = py.parent().and_then(|b| b.parent()) {
                    python["venvPath"] = json!(env.parent().map(|p| p.to_string_lossy().into_owned()).unwrap_or_default());
                    python["venv"] = json!(env.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default());
                }
            }
            ServerSetup { init_options: None, settings: json!({ "python": python }), push_settings: true, extra_npm: Vec::new(), ..Default::default() }
        }
        "yaml" => ServerSetup {
            init_options: None,
            settings: json!({ "yaml": { "validate": true, "hover": true, "completion": true, "format": { "enable": true }, "schemaStore": { "enable": true, "url": "https://www.schemastore.org/api/json/catalog.json" }, "keyOrdering": false } }),
            push_settings: true,
            extra_npm: Vec::new(),
            ..Default::default()
        },
        _ => ServerSetup::default(),
    }
}

/// Schemas for the config files of the web ecosystem (from SchemaStore and
/// the projects themselves). A file's own `$schema` still wins.
pub fn json_schemas() -> Value {
    let list: &[(&[&str], &str)] = &[
        (&["package.json"], "https://json.schemastore.org/package.json"),
        (&["tsconfig.json", "tsconfig.*.json", "tsconfig-*.json"], "https://json.schemastore.org/tsconfig.json"),
        (&["jsconfig.json", "jsconfig.*.json"], "https://json.schemastore.org/jsconfig.json"),
        (&[".eslintrc", ".eslintrc.json"], "https://json.schemastore.org/eslintrc.json"),
        (&[".prettierrc", ".prettierrc.json"], "https://json.schemastore.org/prettierrc.json"),
        (&[".babelrc", ".babelrc.json", "babel.config.json"], "https://json.schemastore.org/babelrc.json"),
        (&[".stylelintrc", ".stylelintrc.json"], "https://json.schemastore.org/stylelintrc.json"),
        (&["lerna.json"], "https://json.schemastore.org/lerna.json"),
        (&["nodemon.json"], "https://json.schemastore.org/nodemon.json"),
        (&[".swcrc"], "https://swc.rs/schema.json"),
        (&["turbo.json"], "https://turbo.build/schema.json"),
        (&["vercel.json"], "https://openapi.vercel.sh/vercel.json"),
        (&["deno.json", "deno.jsonc"], "https://raw.githubusercontent.com/denoland/deno/main/cli/schemas/config-file.v1.json"),
        (&["components.json"], "https://ui.shadcn.com/schema.json"),
        (&["manifest.json", "*.webmanifest", "manifest.webmanifest"], "https://json.schemastore.org/web-manifest-combined.json"),
        (&["composer.json"], "https://getcomposer.org/schema.json"),
        (&[".lintstagedrc", ".lintstagedrc.json"], "https://json.schemastore.org/lintstagedrc.schema.json"),
        (&["angular.json"], "https://raw.githubusercontent.com/angular/angular-cli/main/packages/angular/cli/lib/config/schema.json"),
        (&["netlify.json"], "https://json.schemastore.org/netlify.json"),
        (&["firebase.json"], "https://raw.githubusercontent.com/firebase/firebase-tools/master/schema/firebase-config.json"),
    ];
    Value::Array(list.iter().map(|(m, url)| json!({ "fileMatch": m, "url": url })).collect())
}

// ---------------------------------------------------------------------------
// Dev servers

/// The first local web address in `line` (`http://localhost:5173/`,
/// `http://127.0.0.1:8000`), normalised so the editor's browser can open it
/// (`0.0.0.0` / `[::]` mean "every interface", i.e. localhost).
pub fn find_local_url(line: &str) -> Option<String> {
    static RE: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    let re = RE.get_or_init(|| {
        regex::Regex::new(r"https?://(?:localhost|127\.0\.0\.1|0\.0\.0\.0|\[::1?\]|\[::\]|[A-Za-z0-9-]+\.localhost)(?::\d{2,5})?(?:/[^\s'\x22<>)\]]*)?").expect("valid regex")
    });
    let m = re.find(line)?;
    let url = m.as_str().trim_end_matches(['.', ',', ';', ':']);
    let url = url.replace("://0.0.0.0", "://localhost").replace("://[::]", "://localhost").replace("://[::1]", "://localhost");
    Some(url)
}

// ---------------------------------------------------------------------------
// Live preview

/// A static file server for the workspace with live reload: every HTML page
/// it serves gets a small script that reloads the page (or just its
/// stylesheets) when the server says so, which it does when a file is saved.
/// Listens on 127.0.0.1 only.
pub struct PreviewServer {
    pub root: PathBuf,
    pub port: u16,
    clients: Arc<Mutex<Vec<TcpStream>>>,
    stop: Arc<AtomicBool>,
}

const RELOAD_PATH: &str = "/__ide2/livereload";

const RELOAD_SCRIPT: &str = "<script>(()=>{if(window.__ide2lr)return;window.__ide2lr=1;const c=()=>{const s=new EventSource('/__ide2/livereload');s.onmessage=e=>{if(e.data==='css'){for(const l of document.querySelectorAll('link[rel=\"stylesheet\"]')){const u=new URL(l.href);u.searchParams.set('ide2',Date.now());l.href=u.href;}}else location.reload();};s.onerror=()=>{s.close();setTimeout(c,1000);};};c();})();</script>";

impl PreviewServer {
    /// Serve `root` on port 5500 (Live Server's), or any free port.
    pub fn start(root: &Path) -> std::io::Result<PreviewServer> {
        let listener = TcpListener::bind(("127.0.0.1", 5500)).or_else(|_| TcpListener::bind(("127.0.0.1", 0)))?;
        let port = listener.local_addr()?.port();
        let root = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let clients: Arc<Mutex<Vec<TcpStream>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        {
            let (root, clients, stop) = (root.clone(), clients.clone(), stop.clone());
            std::thread::Builder::new().name("ide2-preview".into()).spawn(move || {
                for conn in listener.incoming() {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    let Ok(conn) = conn else { continue };
                    let (root, clients) = (root.clone(), clients.clone());
                    let _ = std::thread::Builder::new().name("ide2-preview-conn".into()).spawn(move || {
                        let _ = serve_one(conn, &root, &clients);
                    });
                }
            })?;
        }
        Ok(PreviewServer { root, port, clients, stop })
    }

    /// The address of `path` on this server, if it is inside the root.
    pub fn url_for(&self, path: &Path) -> Option<String> {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let rel = path.strip_prefix(&self.root).ok()?;
        let mut url = format!("http://127.0.0.1:{}/", self.port);
        let parts: Vec<String> = rel.components().map(|c| percent_encode(&c.as_os_str().to_string_lossy())).collect();
        url.push_str(&parts.join("/"));
        Some(url)
    }

    /// Tell open pages to reload: just their stylesheets when only CSS
    /// changed.
    pub fn reload(&self, css_only: bool) {
        let msg = if css_only { "data: css\n\n" } else { "data: reload\n\n" };
        let mut clients = self.clients.lock().unwrap_or_else(|e| e.into_inner());
        clients.retain_mut(|c| c.write_all(msg.as_bytes()).and_then(|_| c.flush()).is_ok());
    }

    /// Pages currently connected for live reload.
    #[cfg(test)]
    pub fn connected(&self) -> usize {
        self.clients.lock().map(|c| c.len()).unwrap_or(0)
    }
}

impl Drop for PreviewServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake the accept loop so it sees `stop`.
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Ok(mut c) = self.clients.lock() {
            for s in c.drain(..) {
                let _ = s.shutdown(std::net::Shutdown::Both);
            }
        }
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn content_type(path: &Path) -> &'static str {
    match path.extension().and_then(|e| e.to_str()).map(|e| e.to_ascii_lowercase()).as_deref() {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js" | "mjs" | "cjs") => "text/javascript; charset=utf-8",
        Some("json" | "map") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("wasm") => "application/wasm",
        Some("mp4") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mp3") => "audio/mpeg",
        Some("wav") => "audio/wav",
        Some("txt" | "md") => "text/plain; charset=utf-8",
        Some("xml") => "application/xml",
        Some("pdf") => "application/pdf",
        _ => "application/octet-stream",
    }
}

/// Answer one HTTP request.
fn serve_one(conn: TcpStream, root: &Path, clients: &Mutex<Vec<TcpStream>>) -> std::io::Result<()> {
    conn.set_read_timeout(Some(std::time::Duration::from_secs(10)))?;
    let mut reader = BufReader::new(conn.try_clone()?);
    let mut request_line = String::new();
    reader.by_ref().take(8192).read_line(&mut request_line)?;
    // Skip the headers.
    let mut total = 0;
    loop {
        let mut h = String::new();
        let n = reader.by_ref().take(8192).read_line(&mut h)?;
        total += n;
        if n == 0 || h == "\r\n" || h == "\n" || total > 64 * 1024 {
            break;
        }
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let target = parts.next().unwrap_or("/");
    let mut conn = conn;
    if method != "GET" && method != "HEAD" {
        return respond(&mut conn, "405 Method Not Allowed", "text/plain", b"method not allowed", method == "HEAD");
    }
    let path_part = target.split(['?', '#']).next().unwrap_or("/");
    if path_part == RELOAD_PATH {
        conn.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\nAccess-Control-Allow-Origin: *\r\n\r\n: connected\n\n")?;
        conn.flush()?;
        conn.set_read_timeout(None)?;
        clients.lock().unwrap_or_else(|e| e.into_inner()).push(conn);
        return Ok(());
    }
    let rel = percent_decode(path_part.trim_start_matches('/'));
    if rel.split('/').any(|seg| seg == "..") {
        return respond(&mut conn, "403 Forbidden", "text/plain", b"forbidden", false);
    }
    let mut file = root.join(&rel);
    if file.is_dir() {
        if !path_part.ends_with('/') && !path_part.is_empty() && path_part != "/" {
            let loc = format!("{path_part}/");
            let head = format!("HTTP/1.1 301 Moved Permanently\r\nLocation: {loc}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            conn.write_all(head.as_bytes())?;
            return Ok(());
        }
        file = file.join("index.html");
    } else if !file.exists() && file.extension().is_none() {
        // Pretty URLs: /about → about.html
        let html = file.with_extension("html");
        if html.is_file() {
            file = html;
        }
    }
    // Stay inside the root even through symlinks.
    let canon = std::fs::canonicalize(&file).ok().filter(|c| c.starts_with(root));
    let Some(file) = canon.filter(|c| c.is_file()) else {
        let body = format!("<!doctype html><title>Not found</title><body style=\"font-family:system-ui;padding:2em;color:#888\"><h3>404 — {}</h3>{}</body>", html_escape(&rel), RELOAD_SCRIPT);
        return respond(&mut conn, "404 Not Found", "text/html; charset=utf-8", body.as_bytes(), method == "HEAD");
    };
    let mut body = std::fs::read(&file)?;
    let ct = content_type(&file);
    if ct.starts_with("text/html") {
        body = inject_reload(&body);
    }
    respond(&mut conn, "200 OK", ct, &body, method == "HEAD")
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// The page with the live-reload script added before `</body>` (or at the
/// end when there is none).
fn inject_reload(html: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(html);
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len() + RELOAD_SCRIPT.len());
    match lower.rfind("</body>") {
        Some(i) => {
            out.push_str(&text[..i]);
            out.push_str(RELOAD_SCRIPT);
            out.push_str(&text[i..]);
        }
        None => {
            out.push_str(&text);
            out.push_str(RELOAD_SCRIPT);
        }
    }
    out.into_bytes()
}

fn respond(conn: &mut TcpStream, status: &str, ct: &str, body: &[u8], head_only: bool) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {ct}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    conn.write_all(head.as_bytes())?;
    if !head_only {
        conn.write_all(body)?;
    }
    conn.flush()
}

// ---------------------------------------------------------------------------
// Tags

/// HTML elements that never have a closing tag.
pub const VOID_ELEMENTS: &[&str] = &["area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "param", "source", "track", "wbr", "!doctype"];

/// File types whose markup is HTML-like (auto-closing tags by text).
pub fn is_markup_ext(ext: &str) -> bool {
    matches!(ext, "html" | "htm" | "xhtml" | "vue" | "svelte" | "astro" | "xml" | "svg")
}

/// The tag name of an opening tag that `before` (text up to the caret,
/// ending in the `>` just typed) finishes, if it should get a closing tag:
/// not `</x>`, `<x/>`, `<!-- -->`, a void element, or a `>` inside an
/// attribute value.
pub fn html_close_tag(before: &str, void_elements: bool) -> Option<String> {
    let body = before.strip_suffix('>')?;
    if body.ends_with('/') || body.ends_with('-') || body.ends_with('?') || body.ends_with('%') {
        return None;
    }
    let lt = body.rfind('<')?;
    let tag = &body[lt + 1..];
    let name: String = tag.chars().take_while(|c| c.is_alphanumeric() || matches!(c, '-' | ':' | '.' | '_')).collect();
    if name.is_empty() || !name.chars().next().is_some_and(|c| c.is_alphabetic()) {
        return None;
    }
    // A `>` inside a quoted attribute value or an `{expression}` isn't the
    // end of the tag.
    let (mut dq, mut sq, mut depth) = (false, false, 0i32);
    for c in tag.chars() {
        match c {
            '"' if !sq && depth == 0 => dq = !dq,
            '\'' if !dq && depth == 0 => sq = !sq,
            '{' if !dq && !sq => depth += 1,
            '}' if !dq && !sq => depth -= 1,
            _ => {}
        }
    }
    if dq || sq || depth != 0 {
        return None;
    }
    if void_elements && VOID_ELEMENTS.contains(&name.to_ascii_lowercase().as_str()) {
        return None;
    }
    Some(name)
}

/// After typing `</`: the innermost element still open in `before` (text up
/// to and including the `</`), so its name can be filled in.
pub fn html_close_on_slash(before: &str) -> Option<String> {
    let body = before.strip_suffix("</")?;
    let mut stack: Vec<String> = Vec::new();
    let b = body.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        // Skip comments.
        if body[i..].starts_with("<!--") {
            match body[i..].find("-->") {
                Some(e) => {
                    i += e + 3;
                    continue;
                }
                None => return None,
            }
        }
        let close = b.get(i + 1) == Some(&b'/');
        let start = if close { i + 2 } else { i + 1 };
        let name: String = body[start..].chars().take_while(|c| c.is_alphanumeric() || matches!(c, '-' | ':' | '.' | '_')).collect();
        if name.is_empty() {
            i += 1;
            continue;
        }
        // Find the end of the tag, outside quotes.
        let mut j = start + name.len();
        let (mut dq, mut sq) = (false, false);
        while j < b.len() {
            match b[j] {
                b'"' if !sq => dq = !dq,
                b'\'' if !dq => sq = !sq,
                b'>' if !dq && !sq => break,
                _ => {}
            }
            j += 1;
        }
        if j >= b.len() {
            break;
        }
        let self_closing = b[j - 1] == b'/';
        let lname = name.to_ascii_lowercase();
        if close {
            if let Some(pos) = stack.iter().rposition(|n| n.eq_ignore_ascii_case(&name)) {
                stack.truncate(pos);
            }
        } else if !self_closing && !VOID_ELEMENTS.contains(&lname.as_str()) {
            // Raw text elements: skip to their end tag.
            if matches!(lname.as_str(), "script" | "style" | "textarea" | "pre") {
                let end = format!("</{lname}");
                match body[j..].to_ascii_lowercase().find(&end) {
                    Some(e) => {
                        i = j + e;
                        continue;
                    }
                    None => return Some(name),
                }
            }
            stack.push(name);
        }
        i = j + 1;
    }
    stack.pop()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_urls_are_found_and_normalised() {
        assert_eq!(find_local_url("  ➜  Local:   http://localhost:5173/").as_deref(), Some("http://localhost:5173/"));
        assert_eq!(find_local_url("Server running at http://0.0.0.0:3000.").as_deref(), Some("http://localhost:3000"));
        assert_eq!(find_local_url("Uvicorn running on http://127.0.0.1:8000 (Press CTRL+C)").as_deref(), Some("http://127.0.0.1:8000"));
        assert_eq!(find_local_url("- Local:        http://localhost:3000").as_deref(), Some("http://localhost:3000"));
        assert_eq!(find_local_url("see https://example.com"), None);
    }

    #[test]
    fn closing_tags() {
        assert_eq!(html_close_tag("<div class=\"a\">", true).as_deref(), Some("div"));
        assert_eq!(html_close_tag("<br>", true), None);
        assert_eq!(html_close_tag("<br>", false).as_deref(), Some("br"));
        assert_eq!(html_close_tag("<img src=x/>", true), None);
        assert_eq!(html_close_tag("</div>", true), None);
        assert_eq!(html_close_tag("<!-- x -->", true), None);
        assert_eq!(html_close_tag("<a title=\"1 >", true), None);
        assert_eq!(html_close_tag("<Button onClick={() => go()}>", false).as_deref(), Some("Button"));
        assert_eq!(html_close_tag("<button onClick={() =>", false), None);
        assert_eq!(html_close_tag("<my-el>", true).as_deref(), Some("my-el"));
    }

    #[test]
    fn close_on_slash_finds_innermost_open_element() {
        assert_eq!(html_close_on_slash("<div><p>hi</").as_deref(), Some("p"));
        assert_eq!(html_close_on_slash("<div><p>hi</p></").as_deref(), Some("div"));
        assert_eq!(html_close_on_slash("<ul><li>a<br></").as_deref(), Some("li"));
        assert_eq!(html_close_on_slash("<div><script>if (a<b) {}</script></").as_deref(), Some("div"));
        assert_eq!(html_close_on_slash("<p></p></"), None);
    }

    #[test]
    fn reload_script_goes_before_body_end() {
        let out = String::from_utf8(inject_reload(b"<html><body><h1>x</h1></body></html>")).unwrap();
        assert!(out.contains("<h1>x</h1><script>"));
        assert!(out.ends_with("</body></html>"));
    }

    #[test]
    fn preview_server_serves_and_reloads() {
        let dir = std::env::temp_dir().join(format!("ide2-preview-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("index.html"), "<body>hello</body>").unwrap();
        std::fs::write(dir.join("sub/a b.css"), "body{}").unwrap();
        let srv = PreviewServer::start(&dir).unwrap();
        let get = |path: &str| -> String {
            let mut c = TcpStream::connect(("127.0.0.1", srv.port)).unwrap();
            c.write_all(format!("GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes()).unwrap();
            let mut s = String::new();
            c.read_to_string(&mut s).unwrap();
            s
        };
        let idx = get("/");
        assert!(idx.starts_with("HTTP/1.1 200"), "{idx}");
        assert!(idx.contains("hello") && idx.contains("__ide2/livereload"));
        assert!(get("/sub/a%20b.css").contains("body{}"));
        assert!(get("/../etc/passwd").starts_with("HTTP/1.1 403"));
        assert!(get("/missing.html").starts_with("HTTP/1.1 404"));
        assert_eq!(srv.url_for(&dir.join("sub/a b.css")).unwrap(), format!("http://127.0.0.1:{}/sub/a%20b.css", srv.port));
        // Live reload: a connected page receives the message.
        let mut sse = TcpStream::connect(("127.0.0.1", srv.port)).unwrap();
        sse.write_all(b"GET /__ide2/livereload HTTP/1.1\r\n\r\n").unwrap();
        let mut buf = [0u8; 256];
        let n = sse.read(&mut buf).unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("text/event-stream"));
        for _ in 0..50 {
            if srv.connected() > 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        srv.reload(false);
        let n = sse.read(&mut buf).unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("data: reload"));
        drop(srv);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_tools_from_package_json() {
        let dir = std::env::temp_dir().join(format!("ide2-webproj-test-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("node_modules/eslint")).unwrap();
        std::fs::write(dir.join("node_modules/eslint/package.json"), "{}").unwrap();
        std::fs::write(dir.join("package.json"), r#"{"dependencies":{"react":"19","tailwindcss":"^4"},"devDependencies":{"eslint":"9"}}"#).unwrap();
        std::fs::write(dir.join("eslint.config.js"), "export default []").unwrap();
        let p = WebProject::detect(&dir);
        assert!(p.eslint && p.eslint_flat && p.tailwind && !p.vue);
        let prefs = AddonPrefs { eslint: true, tailwind: true, emmet: true };
        assert_eq!(addon_servers(Path::new("/x/App.tsx"), &p, prefs), vec!["eslint", "tailwindcss", "emmet"]);
        assert_eq!(addon_servers(Path::new("/x/main.ts"), &p, prefs), vec!["eslint", "tailwindcss"]);
        assert_eq!(addon_servers(Path::new("/x/a.vue"), &p, prefs)[0], "typescript");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn typescript_server_follows_the_project() {
        let managed = Path::new("/ide/npm");
        let mut p = WebProject::default();
        // No TypeScript 7 in the project: tsserver, unless asked for native
        // (then the IDE's own copy, installed on first use).
        assert!(ts_native_program("auto", &p, managed).is_none());
        let own = ts_native_program("native", &p, managed).unwrap();
        assert!(own.path.starts_with(managed) && !own.install.is_empty());
        assert_eq!(own.args, vec!["--lsp", "--stdio"]);
        // TypeScript 7 in the project (no tsserver.js): its own native server.
        p.ts_native = Some(PathBuf::from("/p/node_modules/@typescript/typescript-darwin-arm64/lib/tsc"));
        let n = ts_native_program("auto", &p, managed).unwrap();
        assert_eq!(n.path, PathBuf::from("/p/node_modules/@typescript/typescript-darwin-arm64/lib/tsc"));
        assert!(n.install.is_empty());
        assert!(ts_native_program("tsserver", &p, managed).is_none());
        // Vue and Svelte need tsserver's plugins.
        p.vue = true;
        assert!(ts_native_program("auto", &p, managed).is_none());
        p.vue = false;
        // A tsserver the project ships itself wins under auto.
        p.ts_lib = Some(PathBuf::from("/p/node_modules/typescript/lib"));
        assert!(ts_native_program("auto", &p, managed).is_none());
    }

    #[test]
    fn native_typescript_is_found_in_npm_and_pnpm_layouts() {
        let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "x64" };
        let os = if cfg!(target_os = "macos") { "darwin" } else { "linux" };
        let dir = std::env::temp_dir().join(format!("ide2-tsnative-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        // pnpm: node_modules/typescript links into .pnpm, the binary sits beside it.
        let store = dir.join("node_modules/.pnpm/typescript@7.0.2/node_modules");
        let bin = store.join(format!("@typescript/typescript-{os}-{arch}/lib/tsc"));
        std::fs::create_dir_all(bin.parent().unwrap()).unwrap();
        std::fs::create_dir_all(store.join("typescript")).unwrap();
        std::fs::write(&bin, "").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(store.join("typescript"), dir.join("node_modules/typescript")).unwrap();
        let found = native_ts_in(&dir.join("node_modules")).map(|p| std::fs::canonicalize(p).unwrap());
        assert_eq!(found, Some(std::fs::canonicalize(&bin).unwrap()));
        // npm: hoisted next to node_modules/typescript.
        let hoisted = dir.join(format!("node_modules/@typescript/typescript-{os}-{arch}/lib/tsc"));
        std::fs::create_dir_all(hoisted.parent().unwrap()).unwrap();
        std::fs::write(&hoisted, "").unwrap();
        assert_eq!(native_ts_in(&dir.join("node_modules")), Some(hoisted));
        assert_eq!(native_ts_in(&dir.join("nothing")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tsserver_setup_trims_helper_processes() {
        let dir = std::env::temp_dir().join(format!("ide2-tssetup-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("tsconfig.json"), "{}").unwrap();
        let p = WebProject::detect(&dir);
        assert!(p.tsconfig);
        let prefs = crate::settings::Settings { typescript_server: "tsserver".into(), ..Default::default() };
        let s = server_setup("typescript", &p, Path::new("/ide/npm"), &prefs);
        let init = s.init_options.unwrap();
        assert_eq!(init["tsserver"]["useSyntaxServer"], "never");
        assert_eq!(init["disableAutomaticTypingAcquisition"], true);
        assert_eq!(s.env, vec![("NODE_OPTIONS".to_string(), NODE_COMPACT.to_string())]);
        // A JavaScript project keeps type acquisition; the syntax server
        // comes back when asked for.
        std::fs::remove_file(dir.join("tsconfig.json")).unwrap();
        let p = WebProject::detect(&dir);
        let prefs = crate::settings::Settings { typescript_server: "tsserver".into(), ts_syntax_server: true, lsp_node_compact: false, ..Default::default() };
        let s = server_setup("typescript", &p, Path::new("/ide/npm"), &prefs);
        let init = s.init_options.unwrap();
        assert_eq!(init["tsserver"]["useSyntaxServer"], "auto");
        assert!(init.get("disableAutomaticTypingAcquisition").is_none());
        assert!(s.env.is_empty());
        // Pyright checks open files unless asked for the whole workspace.
        let py = server_setup("python", &p, Path::new("/ide/npm"), &crate::settings::Settings::default());
        assert_eq!(py.settings["python"]["analysis"]["diagnosticMode"], "openFilesOnly");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
