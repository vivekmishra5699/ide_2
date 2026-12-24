//! The extension marketplace: search, details and downloads from Open VSX
//! (open-vsx.org, the vendor-neutral registry run by the Eclipse Foundation),
//! and unpacking a downloaded `.vsix` package.
//!
//! Everything here blocks; callers run it on worker threads.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::Value;

use super::manifest::Manifest;

const API: &str = "https://open-vsx.org/api";
/// Largest package that is downloaded.
const MAX_VSIX_BYTES: u64 = 1024 << 20;
/// Most that one install may write to disk. (Extensions that bring a
/// program of their own are large: Claude Code unpacks to 376 MB.)
const MAX_UNPACKED_BYTES: u64 = 2048 << 20;
const MAX_UNPACKED_FILES: usize = 20_000;

/// One search result.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Listing {
    pub namespace: String,
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub version: String,
    pub downloads: u64,
    pub rating: Option<f32>,
    pub icon_url: Option<String>,
    pub download_url: Option<String>,
    pub verified: bool,
    pub deprecated: bool,
}

impl Listing {
    /// `publisher.name`, lower-cased (matches `Manifest::id`).
    pub fn id(&self) -> String {
        format!("{}.{}", self.namespace.to_lowercase(), self.name.to_lowercase())
    }
}

/// Everything the registry says about one extension.
#[derive(Clone, Debug, Default)]
pub struct Details {
    pub listing: Listing,
    pub categories: Vec<String>,
    pub tags: Vec<String>,
    pub license: Option<String>,
    pub repository: Option<String>,
    pub homepage: Option<String>,
    pub readme_url: Option<String>,
    pub manifest_url: Option<String>,
    pub size_bytes: Option<u64>,
    /// `2024-09-06`
    pub published: String,
    pub review_count: u64,
}

/// What to list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    All,
    Themes,
    Languages,
    Snippets,
    IconThemes,
}

impl Category {
    pub const ALL: [Category; 5] = [Category::All, Category::Themes, Category::Languages, Category::Snippets, Category::IconThemes];

    pub fn label(self) -> &'static str {
        match self {
            Category::All => "All",
            Category::Themes => "Themes",
            Category::Languages => "Languages",
            Category::Snippets => "Snippets",
            Category::IconThemes => "Icons",
        }
    }

    /// The registry's category name, extra words always added to the query
    /// (file icon themes share the "Themes" category with colour themes),
    /// and the words that stand in for an empty query.
    ///
    /// The last exists because the registry's own "most downloaded" lists
    /// for languages and snippets are full of language *servers* (Python,
    /// Java…), which only run in VS Code; these words bring up the grammar
    /// and snippet packs instead.
    fn query(self) -> (Option<&'static str>, &'static str, &'static str) {
        match self {
            Category::All => (None, "", ""),
            Category::Themes => (Some("Themes"), "", ""),
            Category::Languages => (Some("Programming Languages"), "", "syntax highlighting"),
            Category::Snippets => (Some("Snippets"), "", "snippets"),
            Category::IconThemes => (Some("Themes"), "icon", ""),
        }
    }
}

/// One HTTP client for every marketplace request, so connections to
/// open-vsx.org are reused: a list's icons and manifests are dozens of small
/// requests, and a fresh TLS handshake for each made them take seconds.
fn http() -> Result<reqwest::blocking::Client, String> {
    static CLIENT: std::sync::OnceLock<Result<reqwest::blocking::Client, String>> = std::sync::OnceLock::new();
    CLIENT.get_or_init(|| reqwest::blocking::Client::builder().user_agent("ide2").connect_timeout(Duration::from_secs(15)).pool_max_idle_per_host(8).build().map_err(|e| e.to_string())).clone()
}

/// A GET with its own overall time limit.
fn get(url: impl reqwest::IntoUrl, timeout_secs: u64) -> Result<reqwest::blocking::RequestBuilder, String> {
    Ok(http()?.get(url).timeout(Duration::from_secs(timeout_secs)))
}

/// A network failure, in words a toast can show.
fn net_error(what: &str, e: reqwest::Error) -> String {
    if e.is_timeout() {
        format!("{what}: the marketplace did not answer in time.")
    } else if e.is_connect() {
        format!("{what}: could not reach open-vsx.org (are you online?).")
    } else if let Some(code) = e.status() {
        format!("{what}: the marketplace answered {code}.")
    } else {
        format!("{what}: {e}")
    }
}

fn str_of(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn listing_from(v: &Value) -> Option<Listing> {
    let files = v.get("files");
    let file = |k: &str| files.and_then(|f| str_of(f, k));
    Some(Listing {
        namespace: str_of(v, "namespace")?,
        name: str_of(v, "name")?,
        display_name: str_of(v, "displayName").or_else(|| str_of(v, "name"))?,
        description: str_of(v, "description").unwrap_or_default(),
        version: str_of(v, "version").unwrap_or_default(),
        downloads: v.get("downloadCount").and_then(Value::as_u64).unwrap_or(0),
        rating: v.get("averageRating").and_then(Value::as_f64).filter(|r| *r > 0.0).map(|r| r as f32),
        icon_url: file("icon"),
        download_url: file("download"),
        verified: v.get("verified").and_then(Value::as_bool).unwrap_or(false),
        deprecated: v.get("deprecated").and_then(Value::as_bool).unwrap_or(false),
    })
}

/// Parse a search response: the results and how many there are in all.
pub fn parse_search(body: &str) -> Result<(Vec<Listing>, u64), String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("Unexpected answer from the marketplace: {e}"))?;
    let list = v.get("extensions").and_then(Value::as_array).ok_or("Unexpected answer from the marketplace.")?;
    let found: Vec<Listing> = list.iter().filter_map(listing_from).collect();
    let total = v.get("totalSize").and_then(Value::as_u64).unwrap_or(found.len() as u64);
    Ok((found, total))
}

pub fn parse_details(body: &str) -> Result<Details, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("Unexpected answer from the marketplace: {e}"))?;
    let listing = listing_from(&v).ok_or("The marketplace does not know this extension.")?;
    let strings = |k: &str| v.get(k).and_then(Value::as_array).map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let file = |k: &str| v.get("files").and_then(|f| str_of(f, k));
    let tags: Vec<String> = strings("tags");
    Ok(Details {
        categories: strings("categories"),
        tags: tags.into_iter().filter(|t| !t.starts_with("__")).collect(),
        // An unresolved `%placeholder%` is not a licence name.
        license: str_of(&v, "license").filter(|l| !l.starts_with('%')),
        repository: str_of(&v, "repository").map(|u| u.trim_start_matches("git+").trim_end_matches(".git").to_string()),
        homepage: str_of(&v, "homepage"),
        readme_url: file("readme"),
        manifest_url: file("manifest"),
        size_bytes: v.get("downloadSizes").and_then(|d| d.get("universal")).and_then(Value::as_u64),
        published: str_of(&v, "timestamp").map(|t| t.chars().take(10).collect()).unwrap_or_default(),
        review_count: v.get("reviewCount").and_then(Value::as_u64).unwrap_or(0),
        listing,
    })
}

/// Search the marketplace. An empty query lists the most downloaded.
pub fn search(query: &str, category: Category, offset: usize, size: usize) -> Result<(Vec<Listing>, u64), String> {
    let (cat, extra, browse) = category.query();
    let typed = query.trim();
    let q = [if typed.is_empty() { browse } else { typed }, extra].iter().filter(|s| !s.is_empty()).copied().collect::<Vec<_>>().join(" ");
    let mut url = reqwest::Url::parse(&format!("{API}/-/search")).map_err(|e| e.to_string())?;
    {
        let mut p = url.query_pairs_mut();
        p.append_pair("size", &size.to_string());
        p.append_pair("offset", &offset.to_string());
        p.append_pair("includeAllVersions", "false");
        if !q.is_empty() {
            p.append_pair("query", &q);
        }
        if let Some(c) = cat {
            p.append_pair("category", c);
        }
        // With words to match, relevance; otherwise the most used first.
        p.append_pair("sortBy", if query.trim().is_empty() { "downloadCount" } else { "relevance" });
        p.append_pair("sortOrder", "desc");
    }
    let body = get(url, 20)?.send().and_then(|r| r.error_for_status()).and_then(|r| r.text()).map_err(|e| net_error("Search failed", e))?;
    parse_search(&body)
}

pub fn details(namespace: &str, name: &str) -> Result<Details, String> {
    let url = format!("{API}/{namespace}/{name}");
    let body = get(&url, 20)?.send().and_then(|r| r.error_for_status()).and_then(|r| r.text()).map_err(|e| net_error("Could not load the extension", e))?;
    parse_details(&body)
}

/// Download a small text file (a README, a manifest).
pub fn fetch_text(url: &str, max_bytes: usize) -> Result<String, String> {
    let bytes = fetch_bytes(url, max_bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

pub fn fetch_bytes(url: &str, max_bytes: usize) -> Result<Vec<u8>, String> {
    let resp = get(url, 30)?.send().and_then(|r| r.error_for_status()).map_err(|e| net_error("Download failed", e))?;
    let mut out = Vec::new();
    resp.take(max_bytes as u64 + 1).read_to_end(&mut out).map_err(|e| format!("Download failed: {e}"))?;
    if out.len() > max_bytes {
        return Err("Download failed: the file is larger than expected.".into());
    }
    Ok(out)
}

/// Download an extension's package and unpack the parts this editor uses
/// into `<root>/<id>-<version>/`. Returns that folder.
pub fn download_and_install(listing: &Listing, root: &Path) -> Result<PathBuf, String> {
    let url = listing.download_url.as_deref().ok_or("The marketplace offers no download for this extension.")?;
    let resp = get(url, 300)?.send().and_then(|r| r.error_for_status()).map_err(|e| net_error("Download failed", e))?;
    if resp.content_length().is_some_and(|n| n > MAX_VSIX_BYTES) {
        return Err("The package is too large to install.".into());
    }
    let mut bytes = Vec::new();
    resp.take(MAX_VSIX_BYTES + 1).read_to_end(&mut bytes).map_err(|e| format!("Download failed: {e}"))?;
    if bytes.len() as u64 > MAX_VSIX_BYTES {
        return Err("The package is too large to install.".into());
    }
    install_vsix(&bytes, root)
}

/// Unpack a `.vsix` (a zip whose `extension/` folder is the extension).
///
/// Only what is used here is written: the manifest, its strings, the
/// README / changelog / licence, the icon, and the folders holding the
/// themes, snippets, grammars and language configurations it declares. An
/// extension's JavaScript and `node_modules` — which would never run — stay
/// in the archive.
pub fn install_vsix(bytes: &[u8], root: &Path) -> Result<PathBuf, String> {
    let bad = |e: zip::result::ZipError| format!("The package could not be read: {e}");
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).map_err(bad)?;
    let read_entry = |zip: &mut zip::ZipArchive<std::io::Cursor<&[u8]>>, name: &str, max: u64| -> Option<String> {
        let mut f = zip.by_name(name).ok()?;
        if f.size() > max {
            return None;
        }
        let mut s = String::new();
        f.read_to_string(&mut s).ok()?;
        Some(s)
    };
    let pkg = read_entry(&mut zip, "extension/package.json", 8 << 20).ok_or("The package has no extension/package.json; it is not a VS Code extension.")?;
    let nls = read_entry(&mut zip, "extension/package.nls.json", 8 << 20);
    let manifest = Manifest::parse(&pkg, nls.as_deref())?;
    if !manifest.has_usable_parts() {
        return Err(format!(
            "{} has no themes, icon themes, snippets or grammars, and its code is written for the web version of VS Code only, so there is nothing to install here.",
            manifest.display_name
        ));
    }
    // An extension with code keeps every file: its scripts load others
    // (and `node_modules`) at run time.
    let keep_all = manifest.main.is_some();
    let mut needed = manifest.needed_paths();
    // An icon theme's pictures usually live outside the folder of its
    // theme file (`dist/icons.json` → `icons/*.svg`): keep their folders.
    let mut icon_pictures = 0usize;
    for t in &manifest.icon_themes {
        let Some(json) = read_entry(&mut zip, &format!("extension/{}", t.path), 32 << 20) else { continue };
        let files = super::icontheme::referenced_files(&t.path, &json);
        icon_pictures += files.len();
        for file in files {
            let dir = match file.rfind('/') {
                Some(cut) => format!("{}/", &file[..cut]),
                None => file,
            };
            if !needed.contains(&dir) {
                needed.push(dir);
            }
        }
    }
    // An icon theme drawn with a font (no picture files) is all this
    // package has: nothing here could show it.
    if icon_pictures == 0 && !manifest.icon_themes.is_empty() && manifest.themes.is_empty() && manifest.snippets.is_empty() && manifest.grammars.is_empty() && manifest.main.is_none() {
        return Err(format!("{} draws its icons with a font, which ide_2 can't use yet (only icon themes made of pictures).", manifest.display_name));
    }
    let wanted = |rel: &str| -> bool {
        if keep_all {
            return true;
        }
        if needed.iter().any(|n| if n.ends_with('/') { rel.starts_with(n.as_str()) } else { rel == n }) {
            return true;
        }
        // Root-level documents and metadata.
        let lower = rel.to_ascii_lowercase();
        !rel.contains('/') && (lower.starts_with("package.") || lower.starts_with("readme") || lower.starts_with("changelog") || lower.starts_with("license") || lower.starts_with("licence"))
    };
    let safe_id: String = manifest.id.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' }).collect();
    let safe_ver: String = manifest.version.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '+') { c } else { '_' }).collect();
    let final_dir = root.join(format!("{safe_id}-{safe_ver}"));
    // Unpack beside the destination and rename into place, so a failure
    // never leaves half an extension where the loader would find it.
    let tmp = root.join(format!(".installing-{safe_id}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).map_err(|e| format!("Could not create {}: {e}", tmp.display()))?;
    let result = (|| -> Result<(), String> {
        let (mut written, mut files) = (0u64, 0usize);
        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(bad)?;
            if entry.is_dir() {
                continue;
            }
            // `enclosed_name` refuses absolute paths and `..` components.
            let Some(path) = entry.enclosed_name() else { continue };
            let Ok(rel) = path.strip_prefix("extension") else { continue };
            let rel_str = rel.to_string_lossy().replace('\\', "/");
            if rel_str.is_empty() || !wanted(&rel_str) {
                continue;
            }
            files += 1;
            written += entry.size();
            if files > MAX_UNPACKED_FILES || written > MAX_UNPACKED_BYTES {
                return Err("The package unpacks to more than an extension reasonably needs; not installing it.".into());
            }
            let dest = tmp.join(rel);
            if let Some(parent) = dest.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            let mode = entry.unix_mode();
            let mut out = std::fs::File::create(&dest).map_err(|e| format!("Could not write {}: {e}", dest.display()))?;
            // The declared size is not trusted for the limit.
            let copied = std::io::copy(&mut (&mut entry).take(MAX_UNPACKED_BYTES + 1), &mut out).map_err(|e| format!("Could not unpack {rel_str}: {e}"))?;
            if copied > MAX_UNPACKED_BYTES {
                return Err("The package unpacks to more than an extension reasonably needs; not installing it.".into());
            }
            // Programs an extension brings (a language server, a CLI) must
            // stay runnable.
            #[cfg(unix)]
            if let Some(mode) = mode.filter(|m| m & 0o111 != 0) {
                use std::os::unix::fs::PermissionsExt;
                let _ = out.set_permissions(std::fs::Permissions::from_mode(mode & 0o755));
            }
            #[cfg(not(unix))]
            let _ = mode;
        }
        Ok(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&tmp);
        return Err(e);
    }
    let _ = std::fs::remove_dir_all(&final_dir);
    std::fs::rename(&tmp, &final_dir).map_err(|e| {
        let _ = std::fs::remove_dir_all(&tmp);
        format!("Could not finish the install: {e}")
    })?;
    Ok(final_dir)
}

/// "470K", "1.2M", "932".
pub fn short_count(n: u64) -> String {
    match n {
        0..=999 => n.to_string(),
        1_000..=9_999 => format!("{:.1}K", n as f64 / 1e3),
        10_000..=999_999 => format!("{}K", n / 1_000),
        1_000_000..=9_999_999 => format!("{:.1}M", n as f64 / 1e6),
        _ => format!("{}M", n / 1_000_000),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::io::Write;

    /// A `.vsix` in memory from `(path, contents)` pairs.
    pub(crate) fn vsix(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut buf = std::io::Cursor::new(Vec::new());
        {
            let mut w = zip::ZipWriter::new(&mut buf);
            let opts = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
            for (name, data) in files {
                w.start_file(*name, opts).unwrap();
                w.write_all(data).unwrap();
            }
            w.finish().unwrap();
        }
        buf.into_inner()
    }

    fn scratch(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("ide2-ext-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    const PKG: &str = r#"{ "name": "night", "publisher": "Acme", "version": "1.2.0", "icon": "images/icon.png", "browser": "./out/main.js",
        "contributes": { "themes": [{ "label": "Night", "uiTheme": "vs-dark", "path": "./themes/night.json" }] } }"#;

    #[test]
    fn a_package_with_code_keeps_every_file() {
        let root = scratch("code");
        let pkg = vsix(&[
            ("extension.vsixmanifest", b"<x/>"),
            ("extension/package.json", br#"{ "name": "lens", "publisher": "x", "displayName": "Lens", "version": "1.0.0", "main": "./out/main.js", "contributes": { "commands": [{ "command": "lens.go", "title": "Go" }] } }"#),
            ("extension/out/main.js", b"exports.activate = () => {}"),
            ("extension/out/lib/util.js", b"1"),
            ("extension/node_modules/x/index.js", b"1"),
            ("extension/node_modules/x/package.json", b"{}"),
            ("extension/media/panel.html", b"<p/>"),
        ]);
        let dir = install_vsix(&pkg, &root).expect("install");
        let has = |p: &str| dir.join(p).exists();
        // Its scripts load each other and `node_modules` at run time.
        assert!(has("package.json") && has("out/main.js") && has("out/lib/util.js") && has("node_modules/x/index.js") && has("node_modules/x/package.json") && has("media/panel.html"));
        // Only what is inside `extension/` belongs to it.
        assert!(!has("extension.vsixmanifest"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn install_keeps_the_usable_parts_and_leaves_the_code() {
        let root = scratch("install");
        let pkg = vsix(&[
            ("extension.vsixmanifest", b"<x/>"),
            ("extension/package.json", PKG.as_bytes()),
            ("extension/README.md", b"# Night"),
            ("extension/themes/night.json", br#"{ "colors": {} }"#),
            ("extension/themes/shared/base.json", b"{}"),
            ("extension/images/icon.png", b"png"),
            ("extension/logo.png", b"not the icon"),
            ("extension/images/screenshot.png", b"big"),
            ("extension/out/main.js", b"console.log(1)"),
            ("extension/node_modules/x/index.js", b"1"),
        ]);
        let dir = install_vsix(&pkg, &root).expect("install");
        assert_eq!(dir, root.join("acme.night-1.2.0"));
        let has = |p: &str| dir.join(p).exists();
        assert!(has("package.json") && has("README.md") && has("themes/night.json") && has("themes/shared/base.json") && has("images/icon.png"));
        assert!(!has("out/main.js") && !has("node_modules") && !has("images/screenshot.png") && !has("extension.vsixmanifest") && !has("logo.png"));
        // An icon at the package root is kept too.
        let root_icon = vsix(&[("extension/package.json", PKG.replace("images/icon.png", "icon.png").as_bytes()), ("extension/icon.png", b"png"), ("extension/themes/night.json", b"{}")]);
        assert!(install_vsix(&root_icon, &root).unwrap().join("icon.png").exists());
        // No temporary folder is left behind.
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 1);
        // Installing again (an update) replaces it.
        assert!(install_vsix(&pkg, &root).is_ok());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn an_icon_theme_brings_its_pictures_from_wherever_they_are() {
        let root = scratch("icons");
        let pkg = vsix(&[
            ("extension/package.json", br#"{ "name": "icons", "publisher": "acme", "version": "1.0.0", "browser": "./dist/ext.js", "contributes": { "iconThemes": [{ "id": "acme-icons", "label": "Acme Icons", "path": "./dist/icons.json" }] } }"#),
            ("extension/dist/icons.json", br#"{ "iconDefinitions": { "file": { "iconPath": "./../icons/file.svg" }, "rs": { "iconPath": "../icons/lang/rust.svg" } }, "file": "file" }"#),
            ("extension/dist/ext.js", b"1"),
            ("extension/icons/file.svg", b"<svg/>"),
            ("extension/icons/lang/rust.svg", b"<svg/>"),
            ("extension/src/unused.ts", b"1"),
        ]);
        let dir = install_vsix(&pkg, &root).expect("install");
        let has = |p: &str| dir.join(p).exists();
        assert!(has("dist/icons.json") && has("icons/file.svg") && has("icons/lang/rust.svg"));
        assert!(!has("src/unused.ts"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_font_only_icon_theme_is_refused_before_anything_is_written() {
        let root = scratch("fonticons");
        let pkg = vsix(&[
            ("extension/package.json", br#"{ "name": "seti", "publisher": "x", "displayName": "Seti Icons", "version": "1.0.0", "contributes": { "iconThemes": [{ "id": "seti", "label": "Seti", "path": "./icons/seti.json" }] } }"#),
            ("extension/icons/seti.json", br#"{ "iconDefinitions": { "_a": { "fontCharacter": "\\E001" } }, "file": "_a" }"#),
            ("extension/icons/seti.woff", b"font"),
        ]);
        let err = install_vsix(&pkg, &root).unwrap_err();
        assert!(err.contains("Seti Icons") && err.contains("font"), "{err}");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn web_only_packages_are_refused_with_a_reason() {
        let root = scratch("codeonly");
        // Code for the web version of VS Code only: nothing here can run it.
        let pkg = vsix(&[("extension/package.json", br#"{ "name": "lens", "publisher": "x", "displayName": "Lens", "version": "1.0.0", "browser": "./a.js", "contributes": { "commands": [] } }"#)]);
        let err = install_vsix(&pkg, &root).unwrap_err();
        assert!(err.contains("Lens") && err.contains("web version"), "{err}");
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        assert!(install_vsix(b"not a zip", &root).is_err());
        assert!(install_vsix(&vsix(&[("readme.txt", b"hi")]), &root).is_err());
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn search_results_parse() {
        let body = r#"{ "offset": 0, "totalSize": 412, "extensions": [
            { "namespace": "dracula-theme", "name": "theme-dracula", "displayName": "Dracula Theme Official", "description": "Dark theme", "version": "2.25.1",
              "downloadCount": 470702, "averageRating": 5.0, "verified": true, "deprecated": false,
              "files": { "download": "https://x/d.vsix", "icon": "https://x/icon.png" } },
            { "namespace": "a", "name": "b", "version": "0.1.0", "files": {} },
            { "name": "no-namespace" } ] }"#;
        let (list, total) = parse_search(body).unwrap();
        assert_eq!(total, 412);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].id(), "dracula-theme.theme-dracula");
        assert_eq!(list[0].downloads, 470702);
        assert_eq!(list[0].rating, Some(5.0));
        assert!(list[0].verified);
        assert_eq!(list[1].display_name, "b");
        assert_eq!(list[1].icon_url, None);
        assert!(parse_search("<html>").is_err());
    }

    #[test]
    fn details_parse() {
        let body = r#"{ "namespace": "dracula-theme", "name": "theme-dracula", "displayName": "Dracula", "version": "2.25.1", "downloadCount": 10,
            "categories": ["Themes"], "tags": ["__web_extension", "dark"], "license": "MIT", "repository": "https://github.com/dracula/visual-studio-code.git",
            "timestamp": "2024-09-06T03:29:53.212374Z", "reviewCount": 3, "downloadSizes": { "universal": 483084 },
            "files": { "download": "https://x/d.vsix", "readme": "https://x/README.md", "manifest": "https://x/package.json" } }"#;
        let d = parse_details(body).unwrap();
        assert_eq!(d.categories, vec!["Themes"]);
        assert_eq!(d.tags, vec!["dark"]);
        assert_eq!(d.repository.as_deref(), Some("https://github.com/dracula/visual-studio-code"));
        assert_eq!(d.published, "2024-09-06");
        assert_eq!(d.size_bytes, Some(483084));
        assert_eq!(d.readme_url.as_deref(), Some("https://x/README.md"));
    }

    #[test]
    fn counts_are_short() {
        assert_eq!(short_count(932), "932");
        assert_eq!(short_count(4_321), "4.3K");
        assert_eq!(short_count(470_702), "470K");
        assert_eq!(short_count(1_250_000), "1.2M");
        assert_eq!(short_count(25_000_000), "25M");
    }
}
