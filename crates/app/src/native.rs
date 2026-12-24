//! C / C++ builds for Run (⌘R) and Debug (F5).
//!
//! * A **CMake** project (`CMakeLists.txt`) builds into `build/` (or an
//!   existing `cmake-build-debug/`), configured as Debug with
//!   `compile_commands.json` so clangd sees the real flags.
//! * A **Make** project builds with `make`.
//! * A lone file is compiled with clang / clang++ (`-g -O0`) into a cache
//!   directory, so nothing lands next to the source.
//!
//! Executables are found by looking for Mach-O / ELF files with the exec
//! bit in the usual output directories.

use std::path::{Path, PathBuf};

use crate::tasks::find_up;
use crate::tools::shell_quote;

pub fn is_c_family(ext: &str) -> bool {
    matches!(ext, "c" | "h" | "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "ipp" | "tpp" | "inl" | "m" | "mm")
}

fn is_cpp(ext: &str) -> bool {
    matches!(ext, "cpp" | "cc" | "cxx" | "c++" | "hpp" | "hh" | "hxx" | "ipp" | "tpp" | "inl" | "mm")
}

fn ext_of(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

/// The CMake build directory for project `dir`: one that already exists,
/// else `build`.
pub fn cmake_build_dir(dir: &Path) -> PathBuf {
    for d in ["build", "cmake-build-debug", "out/build", "build/debug"] {
        if dir.join(d).join("CMakeCache.txt").exists() {
            return dir.join(d);
        }
    }
    dir.join("build")
}

/// Configure (when needed) and build a CMake project.
pub fn cmake_build_command(dir: &Path) -> String {
    let b = cmake_build_dir(dir);
    let rel = b.strip_prefix(dir).unwrap_or(&b).to_string_lossy().to_string();
    let build = format!("cmake --build {} -j", shell_quote(&rel));
    if b.join("CMakeCache.txt").exists() {
        build
    } else {
        format!("{} && {build}", cmake_configure_command(dir))
    }
}

pub fn cmake_configure_command(dir: &Path) -> String {
    let b = cmake_build_dir(dir);
    let rel = b.strip_prefix(dir).unwrap_or(&b).to_string_lossy().to_string();
    format!("cmake -S . -B {} -DCMAKE_BUILD_TYPE=Debug -DCMAKE_EXPORT_COMPILE_COMMANDS=ON", shell_quote(&rel))
}

/// Where single-file builds go.
fn single_out_dir() -> PathBuf {
    std::env::temp_dir().join("ide2-build")
}

/// Compile one source file with debug info: `(shell command, executable)`.
pub fn single_file_build(file: &Path) -> (String, PathBuf) {
    let ext = ext_of(file);
    let stem = file.file_stem().and_then(|s| s.to_str()).unwrap_or("a.out");
    // Distinct directories for same-named files in different folders.
    let tag = {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        file.hash(&mut h);
        format!("{:08x}", h.finish() as u32)
    };
    let out = single_out_dir().join(tag).join(stem);
    let (cc, std) = if is_cpp(&ext) { ("clang++", "-std=c++20") } else if ext == "m" { ("clang", "-fobjc-arc") } else { ("clang", "-std=c17") };
    let extra = if ext == "m" || ext == "mm" { " -framework Foundation" } else { "" };
    let cmd = format!(
        "mkdir -p {dir} && {cc} {std} -g -O0 -Wall -Wextra {src} -o {out}{extra}",
        dir = shell_quote(&out.parent().unwrap_or(Path::new(".")).to_string_lossy()),
        src = shell_quote(&file.to_string_lossy()),
        out = shell_quote(&out.to_string_lossy()),
    );
    (cmd, out)
}

/// How `file` (a C-family source) is built: `(label, command, cwd,
/// known executable, where to look for executables)`.
pub struct Build {
    pub label: String,
    pub command: String,
    pub cwd: PathBuf,
    pub program: Option<PathBuf>,
    pub search: PathBuf,
}

pub fn build_for(root: &Path, file: &Path) -> Build {
    if let Some(dir) = crate::tasks::find_top(root, Some(file), "CMakeLists.txt") {
        return Build { label: "cmake --build".into(), command: cmake_build_command(&dir), search: cmake_build_dir(&dir), cwd: dir, program: None };
    }
    if let Some(dir) = find_up(root, Some(file), "Makefile").or_else(|| find_up(root, Some(file), "makefile")) {
        return Build { label: "make".into(), command: "make".into(), search: dir.clone(), cwd: dir, program: None };
    }
    let (command, out) = single_file_build(file);
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let cc = if is_cpp(&ext_of(file)) { "clang++" } else { "clang" };
    Build { label: format!("{cc} {name}"), command, cwd: file.parent().unwrap_or(root).to_path_buf(), search: out.parent().map(Path::to_path_buf).unwrap_or_default(), program: Some(out) }
}

/// A Mach-O or ELF file with an exec bit.
pub fn is_native_executable(p: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(p) else { return false };
    if !meta.is_file() || meta.len() < 4 {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if meta.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    let mut magic = [0u8; 4];
    let ok = std::fs::File::open(p).and_then(|mut f| std::io::Read::read_exact(&mut f, &mut magic)).is_ok();
    ok && matches!(magic, [0xcf, 0xfa, 0xed, 0xfe] | [0xce, 0xfa, 0xed, 0xfe] | [0xca, 0xfe, 0xba, 0xbe] | [0x7f, b'E', b'L', b'F'])
}

/// Executables under `dir` (a few levels deep), newest first. Skips CMake's
/// own probes, dSYM bundles and dependency trees.
pub fn executables_in(dir: &Path, depth: usize) -> Vec<PathBuf> {
    let mut out: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
    fn walk(d: &Path, depth: usize, out: &mut Vec<(PathBuf, std::time::SystemTime)>) {
        let Ok(rd) = std::fs::read_dir(d) else { return };
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if depth > 0
                    && !name.ends_with(".dSYM")
                    && !name.ends_with(".app")
                    && !matches!(name.as_str(), "CMakeFiles" | "_deps" | "node_modules" | ".git" | "deps" | "incremental")
                {
                    walk(&p, depth - 1, out);
                }
            } else if ft.is_file() && !name.contains('.') || name.ends_with(".out") || name.ends_with(".exe") {
                if is_native_executable(&p) {
                    let t = e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH);
                    out.push((p, t));
                }
            }
        }
    }
    walk(dir, depth, &mut out);
    out.sort_by(|a, b| b.1.cmp(&a.1));
    out.into_iter().map(|(p, _)| p).collect()
}

/// Debuggable programs in the workspace: Rust `target/debug`, CMake build
/// directories, Make outputs, newest first.
pub fn find_programs(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut add = |v: Vec<PathBuf>| {
        for p in v {
            if !out.contains(&p) {
                out.push(p);
            }
        }
    };
    add(executables_in(&root.join("target").join("debug"), 0));
    if root.join("CMakeLists.txt").exists() {
        add(executables_in(&cmake_build_dir(root), 3));
    }
    for d in ["build", "cmake-build-debug", "out", "bin"] {
        add(executables_in(&root.join(d), 3));
    }
    if root.join("Makefile").exists() || root.join("makefile").exists() {
        add(executables_in(root, 0));
    }
    out
}

/// What ⌘R does for a C-family file: build, then run the executable.
pub fn run_command(root: &Path, file: &Path) -> (String, String, PathBuf) {
    let b = build_for(root, file);
    let run = match &b.program {
        Some(p) => shell_quote(&p.to_string_lossy()),
        // A project build: run the newest executable it produced.
        None => {
            let search = shell_quote(&b.search.to_string_lossy());
            format!(
                "exe=$(find {search} -maxdepth 4 -type f -perm +111 ! -path '*/CMakeFiles/*' ! -path '*.dSYM/*' ! -name '*.*' -print0 | xargs -0 ls -t 2>/dev/null | head -n1); \
                 if [ -n \"$exe\" ]; then \"$exe\"; else echo 'No executable was built'; fi"
            )
        }
    };
    let name = file.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    (format!("Run {name}"), format!("{} && {run}", b.command), b.cwd)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_file_gets_debug_flags_and_cpp_standard() {
        let (cmd, out) = single_file_build(Path::new("/tmp/x/hello.cpp"));
        assert!(cmd.contains("clang++ -std=c++20 -g -O0"), "{cmd}");
        assert!(out.ends_with("hello"));
        let (cmd, _) = single_file_build(Path::new("/tmp/x/hello.c"));
        assert!(cmd.contains("clang -std=c17 -g"), "{cmd}");
    }

    #[test]
    fn cmake_project_configures_once() {
        let d = std::env::temp_dir().join(format!("ide2-native-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("src")).unwrap();
        std::fs::write(d.join("CMakeLists.txt"), "project(x)\n").unwrap();
        let b = build_for(&d, &d.join("src/main.cpp"));
        assert!(b.command.starts_with("cmake -S . -B build -DCMAKE_BUILD_TYPE=Debug"), "{}", b.command);
        std::fs::create_dir_all(d.join("build")).unwrap();
        std::fs::write(d.join("build/CMakeCache.txt"), "").unwrap();
        let b = build_for(&d, &d.join("src/main.cpp"));
        assert_eq!(b.command, "cmake --build build -j");
        let _ = std::fs::remove_dir_all(&d);
    }
}
