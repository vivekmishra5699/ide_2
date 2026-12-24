//! Process facts straight from the kernel for the Resource Meter: memory
//! footprint and CPU time (`proc_pid_rusage`), parents and children
//! (`proc_listchildpids`, `proc_pidinfo`), command lines (`sysctl
//! KERN_PROCARGS2`). No `ps` is spawned; each call is one system call.
//! (A child module of `resources`.)
//!
//! The functions are declared here rather than taken from the `libc`
//! crate: they all live in libSystem, which every macOS program links.

#![allow(non_camel_case_types)]

#[cfg(target_os = "macos")]
mod sys {
    use std::ffi::{c_char, c_int, c_void};

    /// `struct rusage_info_v2` (`<sys/resource.h>`).
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct rusage_info_v2 {
        pub ri_uuid: [u8; 16],
        pub ri_user_time: u64,
        pub ri_system_time: u64,
        pub ri_pkg_idle_wkups: u64,
        pub ri_interrupt_wkups: u64,
        pub ri_pageins: u64,
        pub ri_wired_size: u64,
        pub ri_resident_size: u64,
        pub ri_phys_footprint: u64,
        pub ri_proc_start_abstime: u64,
        pub ri_proc_exit_abstime: u64,
        pub ri_child_user_time: u64,
        pub ri_child_system_time: u64,
        pub ri_child_pkg_idle_wkups: u64,
        pub ri_child_interrupt_wkups: u64,
        pub ri_child_pageins: u64,
        pub ri_child_elapsed_abstime: u64,
        pub ri_diskio_bytesread: u64,
        pub ri_diskio_byteswritten: u64,
    }
    pub const RUSAGE_INFO_V2: c_int = 2;

    /// `struct proc_bsdinfo` (`<sys/proc_info.h>`).
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct proc_bsdinfo {
        pub pbi_flags: u32,
        pub pbi_status: u32,
        pub pbi_xstatus: u32,
        pub pbi_pid: u32,
        pub pbi_ppid: u32,
        pub pbi_uid: u32,
        pub pbi_gid: u32,
        pub pbi_ruid: u32,
        pub pbi_rgid: u32,
        pub pbi_svuid: u32,
        pub pbi_svgid: u32,
        pub rfu_1: u32,
        pub pbi_comm: [c_char; 16],
        pub pbi_name: [c_char; 32],
        pub pbi_nfiles: u32,
        pub pbi_pgid: u32,
        pub pbi_pjobc: u32,
        pub e_tdev: u32,
        pub e_tpgid: u32,
        pub pbi_nice: i32,
        pub pbi_start_tvsec: u64,
        pub pbi_start_tvusec: u64,
    }
    pub const PROC_PIDTBSDINFO: c_int = 3;

    #[repr(C)]
    #[derive(Clone, Copy, Default)]
    pub struct mach_timebase_info {
        pub numer: u32,
        pub denom: u32,
    }

    pub const CTL_KERN: c_int = 1;
    pub const KERN_ARGMAX: c_int = 8;
    pub const KERN_PROCARGS2: c_int = 49;
    pub const SIGTERM: c_int = 15;

    unsafe extern "C" {
        pub fn proc_pid_rusage(pid: c_int, flavor: c_int, buffer: *mut c_void) -> c_int;
        pub fn proc_listchildpids(ppid: c_int, buffer: *mut c_void, buffersize: c_int) -> c_int;
        pub fn proc_pidinfo(pid: c_int, flavor: c_int, arg: u64, buffer: *mut c_void, buffersize: c_int) -> c_int;
        pub fn sysctl(name: *mut c_int, namelen: u32, oldp: *mut c_void, oldlenp: *mut usize, newp: *mut c_void, newlen: usize) -> c_int;
        pub fn sysctlbyname(name: *const std::ffi::c_char, oldp: *mut c_void, oldlenp: *mut usize, newp: *mut c_void, newlen: usize) -> c_int;
        pub fn mach_timebase_info(info: *mut mach_timebase_info) -> c_int;
        pub fn kill(pid: c_int, sig: c_int) -> c_int;
    }
}

/// One process's cost right now.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Usage {
    /// Physical footprint in bytes: the "Memory" Activity Monitor shows.
    pub footprint: u64,
    /// Resident set size in bytes (for comparison only).
    pub resident: u64,
    /// User + system CPU time used so far, in nanoseconds.
    pub cpu_ns: u64,
    /// Wake-ups from idle and interrupt wake-ups so far.
    pub wakeups: u64,
}

/// What `proc_pidinfo` says about a process.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Info {
    pub ppid: i32,
    /// Short name (`node`, `zsh`, `Python`).
    pub name: String,
    /// Start time in microseconds since the epoch: with the pid, it tells
    /// a process apart from a later one that reuses the number.
    pub start_us: u64,
}

pub fn own_pid() -> i32 {
    std::process::id() as i32
}

/// Mach time units → nanoseconds (CPU times in `rusage_info` are Mach
/// absolute time: 1:1 on Intel, 125:3 on Apple silicon).
#[cfg(target_os = "macos")]
fn timebase() -> (u64, u64) {
    use std::sync::OnceLock;
    static TB: OnceLock<(u64, u64)> = OnceLock::new();
    *TB.get_or_init(|| {
        let mut tb = sys::mach_timebase_info::default();
        // SAFETY: a valid out-pointer.
        let ok = unsafe { sys::mach_timebase_info(&mut tb) } == 0 && tb.denom != 0;
        if ok {
            (tb.numer as u64, tb.denom as u64)
        } else {
            (1, 1)
        }
    })
}

/// Footprint, CPU time and wake-ups of `pid`; `None` when it is gone or
/// not ours to look at.
#[cfg(target_os = "macos")]
pub fn usage(pid: i32) -> Option<Usage> {
    let mut ri = std::mem::MaybeUninit::<sys::rusage_info_v2>::zeroed();
    // SAFETY: the buffer is a `rusage_info_v2`, as the flavor says.
    let rc = unsafe { sys::proc_pid_rusage(pid, sys::RUSAGE_INFO_V2, ri.as_mut_ptr().cast()) };
    if rc != 0 {
        return None;
    }
    let ri = unsafe { ri.assume_init() };
    let (numer, denom) = timebase();
    let ticks = ri.ri_user_time.saturating_add(ri.ri_system_time) as u128;
    Some(Usage {
        footprint: ri.ri_phys_footprint,
        resident: ri.ri_resident_size,
        cpu_ns: (ticks * numer as u128 / denom as u128) as u64,
        wakeups: ri.ri_pkg_idle_wkups.saturating_add(ri.ri_interrupt_wkups),
    })
}

/// The direct children of `pid`.
#[cfg(target_os = "macos")]
pub fn children(pid: i32) -> Vec<i32> {
    let mut cap = 64usize;
    loop {
        let mut buf = vec![0i32; cap];
        // SAFETY: `buf` holds `cap` ints; the size is passed in bytes.
        let n = unsafe { sys::proc_listchildpids(pid, buf.as_mut_ptr().cast(), (cap * 4) as i32) };
        if n <= 0 {
            return Vec::new();
        }
        let n = n as usize;
        if n < cap || cap >= 8192 {
            buf.truncate(n.min(cap));
            buf.retain(|&p| p > 0);
            return buf;
        }
        cap *= 4;
    }
}

#[cfg(target_os = "macos")]
fn c_name(raw: &[std::ffi::c_char]) -> String {
    let bytes: Vec<u8> = raw.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Parent, name and start time of `pid`.
#[cfg(target_os = "macos")]
pub fn info(pid: i32) -> Option<Info> {
    let mut bi = std::mem::MaybeUninit::<sys::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<sys::proc_bsdinfo>() as i32;
    // SAFETY: the buffer is a `proc_bsdinfo` of `size` bytes.
    let n = unsafe { sys::proc_pidinfo(pid, sys::PROC_PIDTBSDINFO, 0, bi.as_mut_ptr().cast(), size) };
    if n != size {
        return None;
    }
    let bi = unsafe { bi.assume_init() };
    let name = c_name(&bi.pbi_name);
    let name = if name.is_empty() { c_name(&bi.pbi_comm) } else { name };
    Some(Info { ppid: bi.pbi_ppid as i32, name, start_us: bi.pbi_start_tvsec * 1_000_000 + bi.pbi_start_tvusec })
}

/// The command line `pid` was started with (as it reports it: Node and
/// npm rewrite theirs to say what they run).
#[cfg(target_os = "macos")]
pub fn argv(pid: i32) -> Option<Vec<String>> {
    use std::sync::OnceLock;
    static ARGMAX: OnceLock<usize> = OnceLock::new();
    let argmax = *ARGMAX.get_or_init(|| {
        let mut mib = [sys::CTL_KERN, sys::KERN_ARGMAX];
        let mut v: i32 = 0;
        let mut len = std::mem::size_of::<i32>();
        // SAFETY: `v` is an int, `len` its size.
        let rc = unsafe { sys::sysctl(mib.as_mut_ptr(), 2, (&mut v as *mut i32).cast(), &mut len, std::ptr::null_mut(), 0) };
        if rc == 0 && v > 0 {
            v as usize
        } else {
            256 * 1024
        }
    });
    let mut buf = vec![0u8; argmax];
    let mut len = buf.len();
    let mut mib = [sys::CTL_KERN, sys::KERN_PROCARGS2, pid];
    // SAFETY: `buf` holds `len` bytes; the kernel writes at most that.
    let rc = unsafe { sys::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr().cast(), &mut len, std::ptr::null_mut(), 0) };
    if rc != 0 {
        return None;
    }
    buf.truncate(len);
    parse_procargs(&buf)
}

/// `KERN_PROCARGS2` layout: `argc` (int), the executable's path, NUL
/// padding, then `argc` NUL-terminated arguments (the environment follows).
pub fn parse_procargs(buf: &[u8]) -> Option<Vec<String>> {
    if buf.len() < 4 {
        return None;
    }
    let argc = i32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]).max(0) as usize;
    let mut i = 4;
    // The executable path.
    while i < buf.len() && buf[i] != 0 {
        i += 1;
    }
    while i < buf.len() && buf[i] == 0 {
        i += 1;
    }
    let mut out = Vec::with_capacity(argc.min(64));
    while out.len() < argc && i < buf.len() {
        let start = i;
        while i < buf.len() && buf[i] != 0 {
            i += 1;
        }
        out.push(String::from_utf8_lossy(&buf[start..i]).into_owned());
        i += 1;
    }
    Some(out)
}

/// An int-valued `sysctl` by name.
#[cfg(target_os = "macos")]
fn sysctl_int(name: &std::ffi::CStr) -> Option<i32> {
    let mut v: i32 = 0;
    let mut len = std::mem::size_of::<i32>();
    // SAFETY: `v` is an int and `len` its size; `name` is NUL-terminated.
    let rc = unsafe { sys::sysctlbyname(name.as_ptr(), (&mut v as *mut i32).cast(), &mut len, std::ptr::null_mut(), 0) };
    (rc == 0).then_some(v)
}

/// How short the machine is of memory, as the kernel judges it: its
/// pressure level (1 normal, 2 warning, 4 critical — what the dispatch
/// memory-pressure source reports) and the share of memory it counts as
/// available, in percent (`memory_pressure`'s "free percentage").
#[cfg(target_os = "macos")]
pub fn memory_pressure() -> Option<(i32, i32)> {
    Some((sysctl_int(c"kern.memorystatus_vm_pressure_level")?, sysctl_int(c"kern.memorystatus_level").unwrap_or(100)))
}

/// Ask `pid` to end (SIGTERM). Only call it for a process just checked to
/// be one the IDE started (see `still_ours`).
#[cfg(target_os = "macos")]
pub fn terminate(pid: i32) -> bool {
    // SAFETY: plain system call.
    pid > 1 && unsafe { sys::kill(pid, sys::SIGTERM) } == 0
}

#[cfg(not(target_os = "macos"))]
mod fallback {
    use super::*;
    pub fn usage(_pid: i32) -> Option<Usage> {
        None
    }
    pub fn children(_pid: i32) -> Vec<i32> {
        Vec::new()
    }
    pub fn info(_pid: i32) -> Option<Info> {
        None
    }
    pub fn argv(_pid: i32) -> Option<Vec<String>> {
        None
    }
    pub fn terminate(_pid: i32) -> bool {
        false
    }
    pub fn memory_pressure() -> Option<(i32, i32)> {
        None
    }
}
#[cfg(not(target_os = "macos"))]
pub use fallback::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn procargs_layout_is_read() {
        let mut b = Vec::new();
        b.extend_from_slice(&3i32.to_ne_bytes());
        b.extend_from_slice(b"/usr/local/bin/node\0\0\0\0");
        b.extend_from_slice(b"node\0/x/tsserver.js\0--stdio\0PATH=/bin\0");
        assert_eq!(parse_procargs(&b).unwrap(), vec!["node", "/x/tsserver.js", "--stdio"]);
        assert_eq!(parse_procargs(&[1, 0]), None);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn this_process_is_measured() {
        let me = own_pid();
        let u = usage(me).expect("own usage");
        assert!(u.footprint > 1 << 20, "{u:?}");
        // CPU time is in nanoseconds (Mach ticks converted): burn until it
        // says 120 ms; that can't take less wall time than 120 ms spread
        // over every core, and must not take forever.
        let t = std::time::Instant::now();
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1) as f64;
        let mut x = 0u64;
        let burnt = loop {
            for _ in 0..100_000 {
                x = x.wrapping_mul(31).wrapping_add(7);
            }
            let b = (usage(me).unwrap().cpu_ns - u.cpu_ns) as f64 / 1e6;
            if b >= 120.0 || t.elapsed() > std::time::Duration::from_secs(10) {
                break b;
            }
        };
        std::hint::black_box(x);
        let wall = t.elapsed().as_secs_f64() * 1000.0;
        assert!(burnt >= 120.0, "only {burnt} ms of CPU in {wall} ms");
        assert!(burnt <= wall * cores + 5.0, "{burnt} ms of CPU in {wall} ms of wall time");
        let i = info(me).expect("own info");
        assert!(i.ppid > 0);
        assert!(!i.name.is_empty());
        assert!(argv(me).is_some_and(|a| !a.is_empty()));
        // A child shows up under us, with its command line.
        let mut child = std::process::Command::new("/bin/sleep").arg("5").spawn().unwrap();
        let pid = child.id() as i32;
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(children(me).contains(&pid), "{:?}", children(me));
        assert_eq!(info(pid).unwrap().ppid, me);
        assert_eq!(argv(pid).unwrap(), vec!["/bin/sleep", "5"]);
        assert!(terminate(pid));
        let _ = child.wait();
        assert!(usage(pid).is_none() || info(pid).is_none());
    }
}
