//! Clone a repository from a URL: what the text someone pastes means, where
//! the copy goes, and the `git clone` itself with its progress.
//!
//! Pure logic and a blocking `clone`; the sheet is in `onboarding.rs`.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::setup_check::Job;

/// A repository address, and the folder name its copy gets.
#[derive(Clone, Debug, PartialEq)]
pub struct Repo {
    pub url: String,
    pub name: String,
}

/// Sites whose web pages are recognized, so the address of any page of a
/// repository works (`https://github.com/o/r/tree/main/src`).
const SITES: &[&str] = &["github.com", "gitlab.com", "bitbucket.org", "codeberg.org"];

/// Read what was typed or pasted: a URL, `git@host:owner/repo.git`, a whole
/// `git clone …` command, a page of the repository in the browser, or just
/// `owner/repo` (GitHub).
pub fn parse(input: &str) -> Result<Repo, String> {
    let mut t = input.trim();
    if let Some(rest) = t.strip_prefix("git clone ") {
        // The address: the last word that isn't an option or a folder.
        t = rest.split_whitespace().find(|w| !w.starts_with('-')).unwrap_or("");
    }
    let t = t.trim_matches(['"', '\'', '<', '>']).trim();
    if t.is_empty() {
        return Err("Paste the address of a repository.".into());
    }
    if t.contains(char::is_whitespace) || t.chars().any(char::is_control) {
        return Err("An address can't contain spaces.".into());
    }
    // Never something git would read as an option, nor a transport that
    // runs a command.
    if t.starts_with('-') || t.contains("::") {
        return Err("This isn't the address of a repository.".into());
    }
    let url = if let Some((scheme, rest)) = t.split_once("://") {
        match scheme.to_ascii_lowercase().as_str() {
            "https" | "http" => web_address(&scheme.to_ascii_lowercase(), rest)?,
            "ssh" | "git" | "git+ssh" => {
                // `ssh://-oProxyCommand=…` would be an option to ssh.
                if rest.trim_start_matches(|c| c != '@').trim_start_matches('@').starts_with('-') || rest.starts_with('-') {
                    return Err("This isn't the address of a repository.".into());
                }
                t.to_string()
            }
            "file" => t.to_string(),
            other => return Err(format!("\u{201c}{other}\u{201d} addresses can't be cloned.")),
        }
    } else if t.starts_with('/') || t.starts_with("~/") {
        // A repository on this Mac.
        expand(t).to_string_lossy().into_owned()
    } else if let Some((host, path)) = t.split_once(':').filter(|(h, _)| !h.contains('/')) {
        // `git@github.com:owner/repo.git`
        if path.is_empty() || host.is_empty() || host.rsplit('@').next().is_some_and(|h| h.starts_with('-') || h.is_empty()) {
            return Err("This isn't the address of a repository.".into());
        }
        t.to_string()
    } else {
        let parts: Vec<&str> = t.trim_end_matches('/').split('/').collect();
        match parts.as_slice() {
            // `github.com/owner/repo`
            [host, _, _, ..] if host.contains('.') => web_address("https", t)?,
            // `owner/repo`
            [owner, repo] if !owner.is_empty() && !repo.is_empty() && !owner.contains('.') => format!("https://github.com/{owner}/{}.git", repo.trim_end_matches(".git")),
            _ => return Err("This isn't the address of a repository. Try https://github.com/owner/repository.".into()),
        }
    };
    let name = folder_name(&url).ok_or("This address doesn't name a repository.")?;
    Ok(Repo { url, name })
}

/// `host/owner/repo…` as an address to clone: a page inside a repository on
/// a site we know is cut back to the repository.
fn web_address(scheme: &str, rest: &str) -> Result<String, String> {
    let rest = rest.split(['?', '#']).next().unwrap_or(rest).trim_end_matches('/');
    let (host, path) = rest.split_once('/').ok_or("This address doesn't name a repository.")?;
    let site = host.rsplit('@').next().unwrap_or(host).trim_start_matches("www.").to_ascii_lowercase();
    if site.is_empty() || path.is_empty() {
        return Err("This address doesn't name a repository.".into());
    }
    let mut parts: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    if SITES.contains(&site.as_str()) {
        if parts.len() < 2 {
            return Err("This is a page about a person or a team. Add the repository's name.".into());
        }
        // GitLab puts pages of a repository behind `/-/` (and allows groups
        // inside groups); the others have owner and repository only.
        if let Some(i) = parts.iter().position(|p| *p == "-") {
            parts.truncate(i);
        } else if site != "gitlab.com" {
            parts.truncate(2);
        }
        let repo = parts.join("/");
        return Ok(format!("{scheme}://{}/{}.git", host.trim_start_matches("www."), repo.trim_end_matches(".git")));
    }
    Ok(format!("{scheme}://{host}/{}", parts.join("/")))
}

/// The folder git itself would choose: the last part, without `.git`.
fn folder_name(url: &str) -> Option<String> {
    let last = url.trim_end_matches('/').trim_end_matches("/.git").rsplit(['/', ':']).next()?.trim_end_matches(".git");
    let clean: String = last.chars().filter(|c| c.is_alphanumeric() || matches!(c, '.' | '-' | '_' | '+' | ' ')).collect();
    let clean = clean.trim_matches(['.', ' ']).to_string();
    (!clean.is_empty()).then_some(clean)
}

/// `~/x` with the home folder filled in.
pub fn expand(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(h)) => h.join(rest),
        (None, Some(h)) if path == "~" => h,
        _ => PathBuf::from(path),
    }
}

/// Where a copy goes when nobody said: beside the project opened last, else
/// the first usual projects folder there is, else a new `~/Projects`.
pub fn default_parent(recent: &[PathBuf], home: &Path) -> PathBuf {
    if let Some(p) = recent.iter().filter(|r| r.is_dir()).filter_map(|r| r.parent()).find(|p| p.starts_with(home) && *p != home) {
        return p.to_path_buf();
    }
    // By the names on disk: `~/projects` also answers to `~/Projects` on a
    // Mac, and would be shown wrongly.
    let there: Vec<String> = std::fs::read_dir(home).map(|d| d.flatten().filter(|e| e.path().is_dir()).map(|e| e.file_name().to_string_lossy().into_owned()).collect()).unwrap_or_default();
    ["projects", "developer", "code", "dev", "src", "repos", "git", "workspace"].iter().find_map(|w| there.iter().find(|t| t.eq_ignore_ascii_case(w))).map_or_else(|| home.join("Projects"), |d| home.join(d))
}

/// Why the copy can't go to `dest`, if it can't.
pub fn dest_problem(dest: &Path) -> Option<String> {
    if !dest.is_absolute() {
        return Some("Choose a folder to clone into.".into());
    }
    let taken = match std::fs::read_dir(dest) {
        Ok(mut d) => d.next().is_some(),
        Err(_) => dest.exists(),
    };
    taken.then(|| format!("{} already exists and isn't empty. Choose another name or folder.", crate::tabs::tilde(dest)))
}

/// Progress of a clone: the step in words and how far it is (0..1).
#[derive(Clone, Debug, PartialEq)]
pub struct Progress {
    pub text: String,
    pub part: Option<f32>,
}

/// One line of `git clone --progress` for people. `None`: nothing worth
/// showing.
pub fn progress(line: &str) -> Option<Progress> {
    let line = line.strip_prefix("remote: ").unwrap_or(line).trim();
    // git's steps, and the share of the whole each takes.
    const STEPS: &[(&str, &str, f32, f32)] = &[
        ("Enumerating objects", "Preparing", 0.0, 0.0),
        ("Counting objects", "Preparing", 0.0, 0.02),
        ("Compressing objects", "Preparing", 0.02, 0.05),
        ("Receiving objects", "Downloading", 0.05, 0.85),
        ("Resolving deltas", "Unpacking", 0.85, 0.95),
        ("Updating files", "Writing files", 0.95, 1.0),
        ("Checking out files", "Writing files", 0.95, 1.0),
    ];
    let (_, name, from, to) = STEPS.iter().find(|(s, ..)| line.starts_with(s))?;
    let pct = line.split_once('%').and_then(|(a, _)| a.rsplit([' ', ':']).next()?.parse::<f32>().ok()).map(|p| (p / 100.0).clamp(0.0, 1.0));
    // "Receiving objects:  45% (450/1000), 12.30 MiB | 5.10 MiB/s"
    let size = line.split_once("), ").map(|(_, s)| s.trim_end_matches(", done.").trim_end_matches('.').replace(" | ", " at ").replace("MiB", "MB").replace("KiB", "KB").replace("GiB", "GB")).filter(|s| s.contains("B/s"));
    Some(Progress { text: size.map_or(format!("{name}\u{2026}"), |s| format!("{name}\u{2026} {s}")), part: pct.map(|p| from + (to - from) * p) })
}

/// What a failed clone means and what to do about it. `true`: signing in
/// (or answering a question) in a terminal may solve it.
pub fn explain(error: &str) -> (String, bool) {
    let e = error.to_lowercase();
    let says = |words: &[&str]| words.iter().any(|w| e.contains(w));
    if says(&["could not read username", "authentication failed", "terminal prompts disabled", "invalid username"]) {
        return ("The site asked for a sign-in. The repository is private, or the address has a typo.".into(), true);
    }
    let ssh = || ("The site didn't accept this Mac's SSH key. Clone in a terminal to answer its questions, or use the https address.".to_string(), true);
    if says(&["permission denied (publickey", "host key verification failed"]) {
        return ssh();
    }
    if says(&["repository not found", "not found", "does not exist", "does not appear to be a git repository"]) {
        return ("There is no such repository, or it is private and you aren't signed in.".into(), true);
    }
    if says(&["could not resolve host", "nodename nor servname", "network is unreachable", "failed to connect", "couldn't connect", "timed out", "operation too slow"]) {
        return ("The site can't be reached. Check the address and your internet connection.".into(), false);
    }
    if says(&["no space left"]) {
        return ("The disk is full.".into(), false);
    }
    if says(&["permission denied", "could not create", "read-only file system"]) {
        return ("This folder can't be written to. Choose another one.".into(), false);
    }
    // What git adds to nearly every failure over ssh; only when nothing
    // above says more.
    if says(&["could not read from remote repository"]) {
        return ssh();
    }
    let clean = error.trim().lines().next().unwrap_or_default().trim_start_matches("fatal: ").trim_start_matches("error: ").trim();
    (if clean.is_empty() { "git stopped without saying why.".into() } else { clean.to_string() }, false)
}

/// Clone `repo` to `dest` (which `dest_problem` accepted). What a failed or
/// cancelled clone left behind is removed, unless the folder was there
/// before. Submodules are left for later (one that can't be read must not
/// cost the user the whole copy). Blocks.
pub fn clone(job: &Job, repo: &Repo, dest: &Path, on_line: &(dyn Fn(String) + Sync)) -> Result<(), String> {
    if let Some(p) = dest_problem(dest) {
        return Err(p);
    }
    let was_there = dest.exists();
    let parent = dest.parent().ok_or("Choose a folder to clone into.")?;
    std::fs::create_dir_all(parent).map_err(|e| format!("could not create {}: {e}", parent.display()))?;
    let mut cmd: Command = crate::git_cli::git(parent);
    cmd.args(["clone", "--progress", "--"]).arg(&repo.url).arg(dest);
    let result = job.run(cmd, on_line);
    if result.is_err() && !was_there && dest.is_dir() {
        let _ = std::fs::remove_dir_all(dest);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(s: &str) -> String {
        parse(s).unwrap_or_else(|e| panic!("{s}: {e}")).url
    }

    #[test]
    fn everything_people_paste() {
        for s in [
            "https://github.com/rust-lang/rust",
            "https://github.com/rust-lang/rust/",
            "https://github.com/rust-lang/rust.git",
            "https://www.github.com/rust-lang/rust",
            "https://github.com/rust-lang/rust/tree/master/src?tab=readme#top",
            "github.com/rust-lang/rust",
            "rust-lang/rust",
            "git clone https://github.com/rust-lang/rust.git",
            "git clone --depth=1 https://github.com/rust-lang/rust folder",
            "  <https://github.com/rust-lang/rust> ",
        ] {
            assert_eq!(url(s), "https://github.com/rust-lang/rust.git", "{s}");
        }
        assert_eq!(url("git@github.com:o/r.git"), "git@github.com:o/r.git");
        assert_eq!(url("ssh://git@host.example:2222/o/r.git"), "ssh://git@host.example:2222/o/r.git");
        assert_eq!(url("https://gitlab.com/group/sub/repo/-/tree/main"), "https://gitlab.com/group/sub/repo.git");
        assert_eq!(url("https://git.example.org/a/b/c"), "https://git.example.org/a/b/c", "an unknown site is left as it is");
        assert_eq!(parse("https://github.com/o/my.app").unwrap().name, "my.app");
        assert_eq!(parse("git@h:solo.git").unwrap().name, "solo");
        assert_eq!(parse("file:///tmp/x/work.git").unwrap().name, "work");
        assert_eq!(parse("/tmp/x/work/.git").unwrap().name, "work");
    }

    #[test]
    fn what_is_refused() {
        for s in ["", "   ", "hello", "https://github.com", "https://github.com/rust-lang", "--upload-pack=x", "ext::sh -c x", "ext::sh", "ftp://x/y", "a b/c", "ssh://-oProxyCommand=x/y", "ssh://git@-oProxyCommand=x/y", "git@-oProxyCommand=x:y", "javascript:", "https:///x"] {
            assert!(parse(s).is_err(), "{s:?} gave {:?}", parse(s));
        }
    }

    #[test]
    fn progress_reads_like_progress() {
        let p = progress("Receiving objects:  45% (450/1000), 12.30 MiB | 5.10 MiB/s").unwrap();
        assert_eq!(p.text, "Downloading… 12.30 MB at 5.10 MB/s");
        assert!((p.part.unwrap() - 0.41).abs() < 0.001);
        assert_eq!(progress("Updating files: 100% (10/10), done.").unwrap().part, Some(1.0));
        assert_eq!(progress("remote: Counting objects: 100% (3/3), done.").unwrap().text, "Preparing…");
        assert_eq!(progress("Cloning into 'x'..."), None);
        // Never backwards from one step to the next.
        let steps = ["Counting objects: 100%", "Compressing objects: 100%", "Receiving objects: 100%", "Resolving deltas: 100%", "Updating files: 100%"];
        let parts: Vec<f32> = steps.iter().map(|s| progress(s).unwrap().part.unwrap()).collect();
        assert!(parts.windows(2).all(|w| w[0] <= w[1]), "{parts:?}");
    }

    #[test]
    fn failures_in_words() {
        assert!(explain("fatal: could not read Username for 'https://github.com': terminal prompts disabled").1);
        assert!(explain("git@github.com: Permission denied (publickey).").1);
        assert!(!explain("fatal: unable to access 'https://x/': Could not resolve host: x").1);
        assert_eq!(explain("fatal: odd thing"), ("odd thing".into(), false));
        // The cause wins over git's closing line.
        let tail = "fatal: Could not read from remote repository.";
        assert!(explain(&format!("ERROR: Repository not found.\n{tail}")).0.contains("no such repository"));
        assert!(explain(&format!("git@github.com: Permission denied (publickey).\n{tail}")).0.contains("SSH key"));
        assert!(explain(&format!("ssh: Could not resolve hostname x: nodename nor servname provided\n{tail}")).0.contains("can't be reached"));
    }

    #[test]
    fn where_a_copy_goes() {
        let home = std::env::temp_dir().join(format!("ide2-clone-home-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        std::fs::create_dir_all(home.join("work/app")).unwrap();
        assert_eq!(default_parent(&[], &home), home.join("Projects"));
        assert_eq!(default_parent(&[home.join("gone/x"), home.join("work/app")], &home), home.join("work"));
        std::fs::create_dir_all(home.join("dev")).unwrap();
        assert_eq!(default_parent(&[], &home), home.join("dev"));
        std::fs::remove_dir_all(home.join("dev")).unwrap();
        // A project right in the home folder is no hint.
        assert_eq!(default_parent(&[home.join("work")], &home), home.join("Projects"));
        assert!(dest_problem(&home.join("work")).is_some(), "not empty");
        assert!(dest_problem(&home.join("work/app")).is_none(), "empty is fine");
        assert!(dest_problem(Path::new("relative")).is_some());
        let _ = std::fs::remove_dir_all(&home);
    }

    /// A real `git clone` of a repository on this disk, and one that fails.
    #[test]
    fn clones_and_cleans_up() {
        if crate::tools::which("git").is_none() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("ide2-clone-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let src = dir.join("src");
        std::fs::create_dir_all(&src).unwrap();
        std::fs::write(src.join("a.txt"), "hi").unwrap();
        for args in [vec!["init", "-q"], vec!["add", "."], vec!["-c", "user.name=t", "-c", "user.email=t@localhost", "-c", "commit.gpgsign=false", "commit", "-qm", "x"]] {
            assert!(crate::git_cli::git(&src).args(args).status().unwrap().success());
        }
        let repo = parse(&format!("file://{}", src.display())).unwrap();
        assert_eq!(repo.name, "src");
        let dest = dir.join("new/place/copy");
        assert_eq!(clone(&Job::default(), &repo, &dest, &|_| {}), Ok(()));
        assert_eq!(std::fs::read_to_string(dest.join("a.txt")).unwrap(), "hi");
        assert!(clone(&Job::default(), &repo, &dest, &|_| {}).is_err(), "never into a folder with files");
        assert!(dest.join("a.txt").exists());
        let bad = Repo { url: format!("file://{}/nothing", dir.display()), name: "nothing".into() };
        let dest = dir.join("out");
        let e = clone(&Job::default(), &bad, &dest, &|_| {}).unwrap_err();
        assert!(explain(&e).0.contains("no such repository"), "{e}");
        assert!(!dest.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
