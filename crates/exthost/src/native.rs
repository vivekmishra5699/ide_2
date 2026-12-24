//! Functions the JavaScript side calls on `__host`: what neither QuickJS nor
//! LLRT's modules provide and extensions still expect from Node.

use std::io::{Read, Write};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rquickjs::context::EvalOptions;
use rquickjs::{Array, Ctx, Exception, Function, Object, Result, TypedArray, Value};
use sha1::Digest;

fn throw<'js, T>(ctx: &Ctx<'js>, message: impl AsRef<str>) -> Result<T> {
    Err(Exception::throw_message(ctx, message.as_ref()))
}

/// A Node-style error: `ENOENT: no such file or directory, open 'x'` with
/// `code`, `errno`, `syscall` and `path` set, so `err.code === 'ENOENT'`
/// checks in extensions work.
fn throw_io<'js, T>(ctx: &Ctx<'js>, err: &std::io::Error, syscall: &str, path: &str) -> Result<T> {
    use std::io::ErrorKind as K;
    let code = match err.kind() {
        K::NotFound => "ENOENT",
        K::PermissionDenied => "EACCES",
        K::AlreadyExists => "EEXIST",
        K::InvalidInput => "EINVAL",
        K::TimedOut => "ETIMEDOUT",
        K::NotADirectory => "ENOTDIR",
        K::IsADirectory => "EISDIR",
        K::DirectoryNotEmpty => "ENOTEMPTY",
        _ => "EIO",
    };
    let ex = Exception::from_message(ctx.clone(), &format!("{code}: {err}, {syscall} '{path}'"))?;
    ex.as_object().set("code", code)?;
    ex.as_object().set("errno", -err.raw_os_error().unwrap_or(5))?;
    ex.as_object().set("syscall", syscall)?;
    ex.as_object().set("path", path)?;
    Err(ctx.throw(ex.into_value()))
}

/// Bytes of a string (UTF-8), a typed array or an ArrayBuffer.
pub(crate) fn bytes_of<'js>(v: &Value<'js>) -> Option<Vec<u8>> {
    if let Some(s) = v.as_string() {
        return s.to_string().ok().map(String::into_bytes);
    }
    let obj = v.as_object()?;
    if let Some(buf) = obj.as_array_buffer() {
        return buf.as_bytes().map(<[u8]>::to_vec);
    }
    // Any typed array / DataView / Buffer: its window into the buffer.
    let buffer: rquickjs::ArrayBuffer = obj.get("buffer").ok()?;
    let offset: usize = obj.get("byteOffset").ok()?;
    let len: usize = obj.get("byteLength").ok()?;
    let all = buffer.as_bytes()?;
    all.get(offset..offset.checked_add(len)?).map(<[u8]>::to_vec)
}

fn to_u8_array<'js>(ctx: &Ctx<'js>, bytes: Vec<u8>) -> Result<TypedArray<'js, u8>> {
    TypedArray::new(ctx.clone(), bytes)
}

fn millis(t: std::io::Result<SystemTime>) -> f64 {
    t.ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0)
}

/// Run a program to completion (Node's `spawnSync`).
fn spawn_sync<'js>(ctx: Ctx<'js>, file: String, args: Vec<String>, opts: Object<'js>) -> Result<Object<'js>> {
    let out = Object::new(ctx.clone())?;
    let mut cmd = std::process::Command::new(&file);
    cmd.args(&args);
    if let Ok(Some(cwd)) = opts.get::<_, Option<String>>("cwd") {
        if !cwd.is_empty() {
            cmd.current_dir(cwd);
        }
    }
    if let Ok(Some(env)) = opts.get::<_, Option<Object>>("env") {
        cmd.env_clear();
        for key in env.keys::<String>().flatten() {
            if let Ok(Some(val)) = env.get::<_, Option<rquickjs::Coerced<String>>>(key.as_str()) {
                cmd.env(key, val.0);
            }
        }
    }
    let input: Option<Vec<u8>> = opts.get::<_, Value>("input").ok().filter(|v| !v.is_undefined() && !v.is_null()).and_then(|v| bytes_of(&v));
    let timeout: Option<f64> = opts.get::<_, Option<f64>>("timeout").ok().flatten().filter(|t| *t > 0.0);
    cmd.stdin(if input.is_some() { std::process::Stdio::piped() } else { std::process::Stdio::null() });
    cmd.stdout(std::process::Stdio::piped());
    cmd.stderr(std::process::Stdio::piped());

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            let code = if e.kind() == std::io::ErrorKind::NotFound { "ENOENT" } else { "EACCES" };
            out.set("error", format!("spawnSync {file} {code}"))?;
            out.set("errorCode", code)?;
            out.set("status", Value::new_null(ctx.clone()))?;
            out.set("stdout", to_u8_array(&ctx, Vec::new())?)?;
            out.set("stderr", to_u8_array(&ctx, Vec::new())?)?;
            return Ok(out);
        }
    };
    out.set("pid", child.id())?;
    if let (Some(bytes), Some(mut stdin)) = (input, child.stdin.take()) {
        // Written from a thread: a child that fills its output pipe before
        // reading all its input would otherwise block both sides.
        std::thread::spawn(move || {
            let _ = stdin.write_all(&bytes);
        });
    }
    let read_all = |pipe: Option<Box<dyn Read + Send>>| {
        std::thread::spawn(move || {
            let mut buf = Vec::new();
            if let Some(mut p) = pipe {
                let _ = p.read_to_end(&mut buf);
            }
            buf
        })
    };
    let so = read_all(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
    let se = read_all(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));

    let started = Instant::now();
    let mut timed_out = false;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Some(st),
            Ok(None) => {}
            Err(_) => break None,
        }
        if timeout.is_some_and(|t| started.elapsed() > Duration::from_secs_f64(t / 1000.0)) {
            timed_out = true;
            let _ = child.kill();
            break child.wait().ok();
        }
        std::thread::sleep(Duration::from_millis(2));
    };
    let stdout = so.join().unwrap_or_default();
    let stderr = se.join().unwrap_or_default();
    match status.and_then(|s| s.code()) {
        Some(code) if !timed_out => out.set("status", code)?,
        _ => {
            out.set("status", Value::new_null(ctx.clone()))?;
            out.set("signal", if timed_out { "SIGTERM" } else { "SIGKILL" })?;
        }
    }
    if timed_out {
        out.set("error", format!("spawnSync {file} ETIMEDOUT"))?;
        out.set("errorCode", "ETIMEDOUT")?;
    }
    out.set("stdout", to_u8_array(&ctx, stdout)?)?;
    out.set("stderr", to_u8_array(&ctx, stderr)?)?;
    Ok(out)
}

/// Files under `root` (paths relative to it, `/`-separated), skipping what
/// `.gitignore` excludes and the usual heavy folders. `workspace.findFiles`
/// filters the result by glob in JavaScript.
fn list_files(root: String, max: usize, use_ignore: bool) -> Vec<String> {
    let root_path = Path::new(&root);
    let mut out = Vec::new();
    let walker = ignore::WalkBuilder::new(root_path)
        .hidden(false)
        .git_ignore(use_ignore)
        .git_exclude(use_ignore)
        .git_global(false)
        .parents(use_ignore)
        .filter_entry(|e| {
            let name = e.file_name().to_string_lossy();
            !(name == ".git" || name == "node_modules" || name == ".DS_Store")
        })
        .build();
    for entry in walker.flatten() {
        if out.len() >= max {
            break;
        }
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if let Ok(rel) = entry.path().strip_prefix(root_path) {
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
    out
}

/// A file's metadata as numbers (`fs.statSync` is LLRT's; this serves the
/// calls built here: `realpath`, `utimes`, fd-less `fstat` emulation).
fn stat_into<'js>(ctx: &Ctx<'js>, md: &std::fs::Metadata) -> Result<Object<'js>> {
    let o = Object::new(ctx.clone())?;
    o.set("size", md.len() as f64)?;
    o.set("isFile", md.is_file())?;
    o.set("isDirectory", md.is_dir())?;
    o.set("isSymbolicLink", md.file_type().is_symlink())?;
    o.set("mtimeMs", millis(md.modified()))?;
    o.set("ctimeMs", millis(md.created()))?;
    o.set("atimeMs", millis(md.accessed()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        o.set("mode", md.mode())?;
        o.set("ino", md.ino() as f64)?;
        o.set("uid", md.uid())?;
        o.set("gid", md.gid())?;
    }
    Ok(o)
}

pub fn install<'js>(ctx: &Ctx<'js>, host: &Object<'js>) -> Result<()> {
    let c = ctx.clone();

    // --- protocol and logging -------------------------------------------
    host.set("send", Function::new(c.clone(), |text: String| crate::write_frame(&text))?)?;
    host.set(
        "log",
        Function::new(c.clone(), |text: String| {
            let err = std::io::stderr();
            let mut err = err.lock();
            let _ = err.write_all(text.as_bytes());
            if !text.ends_with('\n') {
                let _ = err.write_all(b"\n");
            }
        })?,
    )?;
    host.set(
        "exit",
        Function::new(c.clone(), |code: Option<i32>| -> () {
            crate::proc::kill_all();
            std::process::exit(code.unwrap_or(0))
        })?,
    )?;

    // --- code -----------------------------------------------------------
    // Evaluate `source` as a script named `filename` (stack traces then
    // name the extension's file) and return its value.
    host.set(
        "compile",
        Function::new(c.clone(), |ctx: Ctx<'js>, source: String, filename: String| -> Result<Value<'js>> {
            let mut opts = EvalOptions::default();
            opts.global = true;
            opts.strict = false;
            opts.filename = Some(filename);
            ctx.eval_with_options(source, opts)
        })?,
    )?;
    host.set("gc", Function::new(c.clone(), |ctx: Ctx<'js>| ctx.run_gc())?)?;
    host.set("turn", Function::new(c.clone(), crate::mark_turn)?)?;
    // Whose code runs now, for the watchdog's report.
    host.set("running", Function::new(c.clone(), |id: String| crate::watchdog::set_extension(&id))?)?;
    host.set(
        "memory",
        Function::new(c.clone(), |ctx: Ctx<'js>| -> Result<Object<'js>> {
            // The engine's own accounting: what the heap holds, and what
            // it asked the allocator for.
            let mut usage = std::mem::MaybeUninit::<rquickjs::qjs::JSMemoryUsage>::uninit();
            let usage = unsafe {
                rquickjs::qjs::JS_ComputeMemoryUsage(rquickjs::qjs::JS_GetRuntime(ctx.as_raw().as_ptr()), usage.as_mut_ptr());
                usage.assume_init()
            };
            let o = Object::new(ctx.clone())?;
            o.set("used", usage.memory_used_size as f64)?;
            o.set("allocated", usage.malloc_size as f64)?;
            o.set("limit", usage.malloc_limit as f64)?;
            o.set("objects", usage.obj_count as f64)?;
            Ok(o)
        })?,
    )?;

    // --- crypto ---------------------------------------------------------
    host.set(
        "hash",
        Function::new(c.clone(), |ctx: Ctx<'js>, algorithm: String, data: Value<'js>| -> Result<TypedArray<'js, u8>> {
            let Some(bytes) = bytes_of(&data) else { return throw(&ctx, "hash: data must be a string or a buffer") };
            let digest: Vec<u8> = match algorithm.to_ascii_lowercase().replace('-', "").as_str() {
                "sha1" => sha1::Sha1::digest(&bytes).to_vec(),
                "sha256" => sha2::Sha256::digest(&bytes).to_vec(),
                "sha384" => sha2::Sha384::digest(&bytes).to_vec(),
                "sha512" => sha2::Sha512::digest(&bytes).to_vec(),
                "md5" => md5::Md5::digest(&bytes).to_vec(),
                other => return throw(&ctx, format!("Digest method not supported: {other}")),
            };
            to_u8_array(&ctx, digest)
        })?,
    )?;
    host.set(
        "randomBytes",
        Function::new(c.clone(), |ctx: Ctx<'js>, n: usize| -> Result<TypedArray<'js, u8>> {
            let mut buf = vec![0u8; n.min(1 << 24)];
            if getrandom::fill(&mut buf).is_err() {
                return throw(&ctx, "randomBytes: the system random source failed");
            }
            to_u8_array(&ctx, buf)
        })?,
    )?;

    // --- processes ------------------------------------------------------
    host.set("spawnSync", Function::new(c.clone(), spawn_sync)?)?;
    host.set("spawn", Function::new(c.clone(), crate::proc::spawn)?)?;
    host.set("httpRequest", Function::new(c.clone(), crate::http::request)?)?;
    host.set("killChildren", Function::new(c.clone(), crate::proc::kill_all)?)?;
    host.set("pid", std::process::id())?;
    #[cfg(unix)]
    host.set("ppid", unsafe { libc::getppid() })?;

    // --- system ---------------------------------------------------------
    host.set(
        "hostname",
        Function::new(c.clone(), || -> String {
            #[cfg(unix)]
            {
                let mut buf = [0u8; 256];
                if unsafe { libc::gethostname(buf.as_mut_ptr().cast(), buf.len()) } == 0 {
                    let end = buf.iter().position(|b| *b == 0).unwrap_or(buf.len());
                    return String::from_utf8_lossy(&buf[..end]).into_owned();
                }
            }
            "localhost".to_string()
        })?,
    )?;
    host.set("cpuCount", std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1))?;
    host.set(
        "totalMemory",
        Function::new(c.clone(), || -> f64 {
            #[cfg(unix)]
            {
                let (pages, size) = unsafe { (libc::sysconf(libc::_SC_PHYS_PAGES), libc::sysconf(libc::_SC_PAGESIZE)) };
                if pages > 0 && size > 0 {
                    return pages as f64 * size as f64;
                }
            }
            0.0
        })?,
    )?;

    // --- files ----------------------------------------------------------
    host.set("listFiles", Function::new(c.clone(), |root: String, max: Option<usize>, use_ignore: Option<bool>| list_files(root, max.unwrap_or(20_000), use_ignore.unwrap_or(true)))?)?;
    host.set(
        "realpath",
        Function::new(c.clone(), |ctx: Ctx<'js>, path: String| -> Result<String> {
            match std::fs::canonicalize(&path) {
                Ok(p) => Ok(p.to_string_lossy().into_owned()),
                Err(e) => throw_io(&ctx, &e, "realpath", &path),
            }
        })?,
    )?;
    host.set(
        "readlink",
        Function::new(c.clone(), |ctx: Ctx<'js>, path: String| -> Result<String> {
            match std::fs::read_link(&path) {
                Ok(p) => Ok(p.to_string_lossy().into_owned()),
                Err(e) => throw_io(&ctx, &e, "readlink", &path),
            }
        })?,
    )?;
    host.set(
        "copyFile",
        Function::new(c.clone(), |ctx: Ctx<'js>, from: String, to: String| -> Result<()> {
            match std::fs::copy(&from, &to) {
                Ok(_) => Ok(()),
                Err(e) => throw_io(&ctx, &e, "copyfile", &from),
            }
        })?,
    )?;
    host.set(
        "appendFile",
        Function::new(c.clone(), |ctx: Ctx<'js>, path: String, data: Value<'js>| -> Result<()> {
            let Some(bytes) = bytes_of(&data) else { return throw(&ctx, "appendFile: data must be a string or a buffer") };
            let res = std::fs::OpenOptions::new().create(true).append(true).open(&path).and_then(|mut f| f.write_all(&bytes));
            match res {
                Ok(()) => Ok(()),
                Err(e) => throw_io(&ctx, &e, "open", &path),
            }
        })?,
    )?;
    host.set(
        "unlink",
        Function::new(c.clone(), |ctx: Ctx<'js>, path: String| -> Result<()> {
            match std::fs::remove_file(&path) {
                Ok(()) => Ok(()),
                Err(e) => throw_io(&ctx, &e, "unlink", &path),
            }
        })?,
    )?;
    host.set(
        "truncate",
        Function::new(c.clone(), |ctx: Ctx<'js>, path: String, len: Option<f64>| -> Result<()> {
            let res = std::fs::OpenOptions::new().write(true).open(&path).and_then(|f| f.set_len(len.unwrap_or(0.0).max(0.0) as u64));
            match res {
                Ok(()) => Ok(()),
                Err(e) => throw_io(&ctx, &e, "open", &path),
            }
        })?,
    )?;
    // `[name, isFile, isDirectory, isSymbolicLink]` per entry, without
    // following links: `readdir(withFileTypes)` and directory walks.
    host.set(
        "readDir",
        Function::new(c.clone(), |ctx: Ctx<'js>, path: String| -> Result<Array<'js>> {
            let rd = match std::fs::read_dir(&path) {
                Ok(rd) => rd,
                Err(e) => return throw_io(&ctx, &e, "scandir", &path),
            };
            let out = Array::new(ctx.clone())?;
            let mut i = 0;
            let mut entries: Vec<(String, bool, bool, bool)> = Vec::new();
            for e in rd.flatten() {
                let ft = e.file_type().ok();
                entries.push((
                    e.file_name().to_string_lossy().into_owned(),
                    ft.is_some_and(|t| t.is_file()),
                    ft.is_some_and(|t| t.is_dir()),
                    ft.is_some_and(|t| t.is_symlink()),
                ));
            }
            entries.sort();
            for (name, file, dir, link) in entries {
                let row = Array::new(ctx.clone())?;
                row.set(0, name)?;
                row.set(1, file)?;
                row.set(2, dir)?;
                row.set(3, link)?;
                out.set(i, row)?;
                i += 1;
            }
            Ok(out)
        })?,
    )?;
    // Metadata, or null when the path does not exist (no exception: cheap
    // `existsSync` and module resolution probes).
    host.set(
        "statOrNull",
        Function::new(c.clone(), |ctx: Ctx<'js>, path: String, follow: Option<bool>| -> Result<Value<'js>> {
            let md = if follow.unwrap_or(true) { std::fs::metadata(&path) } else { std::fs::symlink_metadata(&path) };
            match md {
                Ok(md) => Ok(stat_into(&ctx, &md)?.into_value()),
                Err(_) => Ok(Value::new_null(ctx.clone())),
            }
        })?,
    )?;
    // Bytes `[start, start+length)` of a file (streams, `fs.read`).
    host.set(
        "readRange",
        Function::new(c.clone(), |ctx: Ctx<'js>, path: String, start: f64, length: f64| -> Result<TypedArray<'js, u8>> {
            use std::io::{Seek, SeekFrom};
            let res = (|| -> std::io::Result<Vec<u8>> {
                let mut f = std::fs::File::open(&path)?;
                f.seek(SeekFrom::Start(start.max(0.0) as u64))?;
                let mut buf = Vec::new();
                f.take(length.max(0.0) as u64).read_to_end(&mut buf)?;
                Ok(buf)
            })();
            match res {
                Ok(buf) => to_u8_array(&ctx, buf),
                Err(e) => throw_io(&ctx, &e, "read", &path),
            }
        })?,
    )?;
    // Text of a file, or null when it can't be read (no exception).
    host.set(
        "readTextOrNull",
        Function::new(c.clone(), |ctx: Ctx<'js>, path: String| -> Result<Value<'js>> {
            match std::fs::read(&path) {
                Ok(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    let text = text.strip_prefix('\u{feff}').unwrap_or(&text);
                    Ok(rquickjs::String::from_str(ctx.clone(), text)?.into_value())
                }
                Err(_) => Ok(Value::new_null(ctx.clone())),
            }
        })?,
    )?;
    host.set("now", Function::new(c.clone(), || -> f64 { SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs_f64() * 1000.0).unwrap_or(0.0) })?)?;
    // Cost accounting (the editor's Resource Meter): CPU time of the
    // thread JavaScript runs on, in ms, and the process's memory footprint
    // in bytes (what Activity Monitor shows). Both are cheap system calls.
    host.set("cpuNow", Function::new(c.clone(), thread_cpu_ms)?)?;
    host.set("footprint", Function::new(c.clone(), footprint_bytes)?)?;
    Ok(())
}

fn thread_cpu_ms() -> f64 {
    let mut ts = libc::timespec { tv_sec: 0, tv_nsec: 0 };
    // SAFETY: a valid out-pointer for the duration of the call.
    if unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) } != 0 {
        return 0.0;
    }
    ts.tv_sec as f64 * 1000.0 + ts.tv_nsec as f64 / 1e6
}

#[cfg(target_os = "macos")]
fn footprint_bytes() -> f64 {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: the buffer is a `rusage_info_v2`, as the flavor asks for.
    let rc = unsafe { libc::proc_pid_rusage(libc::getpid(), libc::RUSAGE_INFO_V2, info.as_mut_ptr().cast()) };
    if rc != 0 {
        return 0.0;
    }
    unsafe { info.assume_init() }.ri_phys_footprint as f64
}

#[cfg(not(target_os = "macos"))]
fn footprint_bytes() -> f64 {
    0.0
}
