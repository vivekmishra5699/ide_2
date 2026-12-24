use std::collections::HashMap;

/// Configuration for a language server.
#[derive(Debug, Clone)]
pub struct LspServerConfig {
    /// Registry key: one entry per *server*, shared by every language it
    /// serves (TypeScript and JavaScript are one `typescript` entry).
    pub language_id: String,
    pub server_name: String,
    pub command: String,
    pub args: Vec<String>,
    pub file_extensions: Vec<String>,
    /// npm packages that provide `command`, when the server is distributed
    /// that way — lets the IDE install it itself. Empty otherwise.
    pub npm_packages: Vec<String>,
    /// A Go module path (`golang.org/x/tools/gopls@latest`) that `go install`
    /// builds into the IDE's own bin directory. Empty when not a Go tool.
    pub go_install: String,
    /// A URL of a single prebuilt macOS binary, downloaded into the IDE's
    /// own bin directory. Empty when there is none.
    pub download_url: String,
    /// How to get the server when it is neither installed nor installable
    /// by the IDE. Shown to the user.
    pub install_hint: String,
}

/// Registry of known language servers with built-in defaults.
pub struct LspRegistry {
    servers: HashMap<String, LspServerConfig>,
}

impl Default for LspRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl LspRegistry {
    pub fn new() -> Self {
        let mut registry = Self {
            servers: HashMap::new(),
        };
        registry.register_defaults();
        registry
    }

    fn register_defaults(&mut self) {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        let mut add = |key: &str, name: &str, command: &str, args: &[&str], exts: &[&str], npm: &[&str], hint: &str| {
            self.register(LspServerConfig {
                language_id: key.to_string(),
                server_name: name.to_string(),
                command: command.to_string(),
                args: s(args),
                file_extensions: s(exts),
                npm_packages: s(npm),
                go_install: String::new(),
                download_url: String::new(),
                install_hint: hint.to_string(),
            });
        };
        add("rust", "rust-analyzer", "rust-analyzer", &[], &["rs"], &[], "rustup component add rust-analyzer");
        // One server for TS and JS (it is the only viable one for either).
        add(
            "typescript",
            "typescript-language-server",
            "typescript-language-server",
            &["--stdio"],
            &["ts", "tsx", "mts", "cts", "js", "jsx", "mjs", "cjs"],
            // TypeScript 7 is the native compiler and ships no `tsserver.js`,
            // which this server drives; stay on the last JS release line.
            &["typescript-language-server", "typescript@<7"],
            "npm i -g typescript typescript-language-server",
        );
        add("python", "pyright", "pyright-langserver", &["--stdio"], &["py", "pyi"], &["pyright"], "npm i -g pyright");
        add("go", "gopls", "gopls", &["serve"], &["go", "mod"], &[], "install Go from go.dev, then reopen the file");
        add(
            "c",
            "clangd",
            "clangd",
            &["--background-index", "--clang-tidy", "--header-insertion=iwyu", "--completion-style=detailed"],
            &["c", "h", "cpp", "hpp", "cc", "cxx", "hh", "hxx", "ipp", "tpp", "inl", "ino", "cu", "cuh", "m", "mm"],
            &[],
            "install clangd (xcode-select --install, or brew install llvm)",
        );
        add("dart", "dart", "dart", &["language-server", "--protocol=lsp"], &["dart"], &[], "install the Dart or Flutter SDK");
        add("json", "json-languageserver", "vscode-json-language-server", &["--stdio"], &["json", "jsonc"], &["vscode-langservers-extracted"], "");
        add("css", "css-languageserver", "vscode-css-language-server", &["--stdio"], &["css", "scss", "less"], &["vscode-langservers-extracted"], "");
        add("html", "html-languageserver", "vscode-html-language-server", &["--stdio"], &["html", "htm"], &["vscode-langservers-extracted"], "");
        // Web frameworks. Vue's server only covers templates and styles;
        // script blocks go through the TypeScript server with the Vue plugin
        // (installed alongside, see `typescript_plugins`).
        add(
            "vue",
            "vue-language-server",
            "vue-language-server",
            &["--stdio"],
            &["vue"],
            &["@vue/language-server", "@vue/typescript-plugin", "typescript@<7"],
            "npm i -g @vue/language-server",
        );
        add("svelte", "svelte-language-server", "svelteserver", &["--stdio"], &["svelte"], &["svelte-language-server", "typescript@<7"], "npm i -g svelte-language-server");
        add("astro", "astro-language-server", "astro-ls", &["--stdio"], &["astro"], &["@astrojs/language-server", "typescript@<7"], "npm i -g @astrojs/language-server");
        // Add-on servers: they run next to a file's main server, only in
        // projects that use the tool (see the app's web project detection).
        add(
            "eslint",
            "eslint",
            "vscode-eslint-language-server",
            &["--stdio"],
            &["js", "jsx", "mjs", "cjs", "ts", "tsx", "mts", "cts", "vue", "svelte", "astro"],
            &["vscode-langservers-extracted"],
            "",
        );
        add(
            "tailwindcss",
            "tailwindcss",
            "tailwindcss-language-server",
            &["--stdio"],
            &["html", "htm", "css", "scss", "less", "js", "jsx", "ts", "tsx", "vue", "svelte", "astro", "mdx"],
            &["@tailwindcss/language-server"],
            "",
        );
        add(
            "emmet",
            "emmet",
            "emmet-language-server",
            &["--stdio"],
            &["html", "htm", "css", "scss", "less", "jsx", "tsx", "vue", "svelte", "astro"],
            &["@olrtg/emmet-language-server"],
            "",
        );
        add("lua", "lua-language-server", "lua-language-server", &[], &["lua"], &[], "brew install lua-language-server");
        add("yaml", "yaml-language-server", "yaml-language-server", &["--stdio"], &["yaml", "yml"], &["yaml-language-server"], "");
        add("bash", "bash-language-server", "bash-language-server", &["start"], &["sh", "bash", "zsh"], &["bash-language-server"], "");
        add("markdown", "marksman", "marksman", &["server"], &["md", "markdown", "mdx"], &[], "brew install marksman");
        // taplo: the npm build carries the language server too.
        add("toml", "taplo", "taplo", &["lsp", "stdio"], &["toml"], &["@taplo/cli"], "npm i -g @taplo/cli");
        if let Some(c) = self.servers.get_mut("go") {
            c.go_install = "golang.org/x/tools/gopls@latest".into();
        }
        if let Some(c) = self.servers.get_mut("markdown") {
            c.download_url = "https://github.com/artempyanykh/marksman/releases/latest/download/marksman-macos".into();
        }
    }

    pub fn register(&mut self, config: LspServerConfig) {
        self.servers.insert(config.language_id.clone(), config);
    }

    pub fn get(&self, language_id: &str) -> Option<&LspServerConfig> {
        self.servers.get(language_id)
    }

    /// Find the language server config by file extension.
    pub fn get_by_extension(&self, ext: &str) -> Option<&LspServerConfig> {
        let ext_lower = ext.to_lowercase();
        self.servers.values().find(|config| {
            config.file_extensions.iter().any(|e| e == &ext_lower)
        })
    }

    pub fn all(&self) -> Vec<&LspServerConfig> {
        self.servers.values().collect()
    }
}

/// The `languageId` a document of this extension is announced with in
/// `textDocument/didOpen` (distinct from the registry key: `tsx` is served by
/// the `typescript` server but is a `typescriptreact` document).
pub fn document_language_id(ext: &str) -> &'static str {
    match ext.to_ascii_lowercase().as_str() {
        "rs" => "rust",
        "ts" | "mts" | "cts" => "typescript",
        "tsx" => "typescriptreact",
        "js" | "mjs" | "cjs" => "javascript",
        "jsx" => "javascriptreact",
        "py" | "pyi" => "python",
        "go" => "go",
        "c" | "h" => "c",
        "cpp" | "hpp" | "cc" | "cxx" | "hh" | "hxx" | "ipp" | "tpp" | "inl" | "ino" => "cpp",
        "cu" | "cuh" => "cuda-cpp",
        "m" => "objective-c",
        "mm" => "objective-cpp",
        "dart" => "dart",
        "json" => "json",
        "jsonc" | "json5" => "jsonc",
        "css" => "css",
        "scss" => "scss",
        "less" => "less",
        "html" | "htm" => "html",
        "vue" => "vue",
        "svelte" => "svelte",
        "astro" => "astro",
        "lua" => "lua",
        "yaml" | "yml" => "yaml",
        "sh" | "bash" | "zsh" => "shellscript",
        "md" | "markdown" => "markdown",
        "mdx" => "mdx",
        "toml" => "toml",
        "mod" => "go.mod",
        _ => "plaintext",
    }
}

/// Languages chosen by hand (the language picker) or found from a `#!`
/// line, as the extension that stands for them, by path. Everything that
/// picks a language from a path (highlighting, servers, the status bar)
/// asks here first.
static OVERRIDES: std::sync::RwLock<Option<HashMap<std::path::PathBuf, &'static str>>> = std::sync::RwLock::new(None);
static ANY_OVERRIDE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Set (`Some(ext)`) or clear the language of `path`.
pub fn set_language_override(path: &std::path::Path, ext: Option<&'static str>) {
    let mut g = OVERRIDES.write().unwrap_or_else(|e| e.into_inner());
    let map = g.get_or_insert_with(HashMap::new);
    match ext {
        Some(e) => {
            map.insert(path.to_path_buf(), e);
        }
        None => {
            map.remove(path);
        }
    }
    ANY_OVERRIDE.store(!map.is_empty(), std::sync::atomic::Ordering::Release);
}

/// The extension standing for `path`'s language when it was set by hand.
pub fn language_override(path: &std::path::Path) -> Option<&'static str> {
    if !ANY_OVERRIDE.load(std::sync::atomic::Ordering::Acquire) {
        return None;
    }
    OVERRIDES.read().unwrap_or_else(|e| e.into_inner()).as_ref()?.get(path).copied()
}

/// `path`, or a stand-in name with the extension of its chosen language.
pub fn path_for_language(path: &std::path::Path) -> std::borrow::Cow<'_, std::path::Path> {
    match language_override(path) {
        Some(ext) => std::borrow::Cow::Owned(std::path::PathBuf::from(format!("/language-override.{ext}"))),
        None => std::borrow::Cow::Borrowed(path),
    }
}

/// `document_language_id` for a whole path: some JSON files allow comments
/// (`tsconfig.json`, VS Code settings) and must be announced as `jsonc`, or
/// the JSON server flags every comment as an error.
pub fn document_language_id_for_path(path: &std::path::Path) -> &'static str {
    if let Some(ext) = language_override(path) {
        return document_language_id(ext);
    }
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("").to_ascii_lowercase();
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
    if ext.eq_ignore_ascii_case("json") && is_jsonc_name(&name, path) {
        return "jsonc";
    }
    document_language_id(ext)
}

/// JSON files that are read with comments allowed.
pub fn is_jsonc_name(name: &str, path: &std::path::Path) -> bool {
    let in_vscode = path.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()) == Some(".vscode");
    in_vscode
        || name.starts_with("tsconfig")
        || name.starts_with("jsconfig")
        || matches!(
            name,
            ".eslintrc.json" | ".babelrc" | ".babelrc.json" | "babel.config.json" | ".swcrc" | "devcontainer.json" | ".devcontainer.json" | "turbo.json" | "deno.json" | "biome.json" | "biome.jsonc" | ".oxlintrc.json" | "api-extractor.json" | "typedoc.json" | ".jshintrc" | "nest-cli.json" | "lerna.json"
        )
}
