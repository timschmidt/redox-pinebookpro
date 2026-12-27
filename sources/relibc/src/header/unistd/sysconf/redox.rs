use core::convert::TryInto;

use crate::{
    error::Errno,
    fs::File,
    header::{errno, fcntl, limits, semaphore, signal, sys_statvfs, unistd::sysconf::constants::*},
    io::Read,
    out::Out,
    platform::{
        self, Pal, Sys,
        types::{c_int, c_long},
    },
};

/// The values Redox used before the constants were unified (aedcb682).
/// Rust's `libc` crate (0.2.191 and earlier) still passes them, so without
/// these `std::thread::available_parallelism()` fails with EINVAL, and with
/// it `cargo build`. None of them is used by a current constant.
/// Linux's number. Python's asyncio reads os.sysconf("SC_IOV_MAX") when the
/// socket module has sendmsg, and fails to import without it.
pub const _SC_IOV_MAX: c_int = 60;

// The other names POSIX gives sysconf(), numbered as in glibc like the
// constants module (Rust's libc crate and programs built for Linux pass
// these numbers). The cache-geometry names (185-199) are left out: 190 and
// 191 are legacy Redox numbers below.
pub const _SC_JOB_CONTROL: c_int = 7;
pub const _SC_SAVED_IDS: c_int = 8;
pub const _SC_PRIORITY_SCHEDULING: c_int = 10;
pub const _SC_ASYNCHRONOUS_IO: c_int = 12;
pub const _SC_PRIORITIZED_IO: c_int = 13;
pub const _SC_SYNCHRONIZED_IO: c_int = 14;
pub const _SC_FSYNC: c_int = 15;
pub const _SC_MAPPED_FILES: c_int = 16;
pub const _SC_MEMLOCK: c_int = 17;
pub const _SC_MEMLOCK_RANGE: c_int = 18;
pub const _SC_MEMORY_PROTECTION: c_int = 19;
pub const _SC_MESSAGE_PASSING: c_int = 20;
pub const _SC_AIO_LISTIO_MAX: c_int = 23;
pub const _SC_AIO_MAX: c_int = 24;
pub const _SC_AIO_PRIO_DELTA_MAX: c_int = 25;
pub const _SC_DELAYTIMER_MAX: c_int = 26;
pub const _SC_MQ_OPEN_MAX: c_int = 27;
pub const _SC_MQ_PRIO_MAX: c_int = 28;
pub const _SC_RTSIG_MAX: c_int = 31;
pub const _SC_SEM_NSEMS_MAX: c_int = 32;
pub const _SC_SEM_VALUE_MAX: c_int = 33;
pub const _SC_TIMER_MAX: c_int = 35;
pub const _SC_BC_BASE_MAX: c_int = 36;
pub const _SC_BC_DIM_MAX: c_int = 37;
pub const _SC_BC_SCALE_MAX: c_int = 38;
pub const _SC_BC_STRING_MAX: c_int = 39;
pub const _SC_COLL_WEIGHTS_MAX: c_int = 40;
pub const _SC_EXPR_NEST_MAX: c_int = 42;
pub const _SC_LINE_MAX: c_int = 43;
pub const _SC_2_VERSION: c_int = 46;
pub const _SC_2_C_BIND: c_int = 47;
pub const _SC_2_C_DEV: c_int = 48;
pub const _SC_2_FORT_DEV: c_int = 49;
pub const _SC_2_FORT_RUN: c_int = 50;
pub const _SC_2_SW_DEV: c_int = 51;
pub const _SC_2_LOCALEDEF: c_int = 52;
pub const _SC_THREAD_SAFE_FUNCTIONS: c_int = 68;
pub const _SC_THREAD_DESTRUCTOR_ITERATIONS: c_int = 73;
pub const _SC_THREAD_KEYS_MAX: c_int = 74;
pub const _SC_THREAD_STACK_MIN: c_int = 75;
pub const _SC_THREAD_THREADS_MAX: c_int = 76;
pub const _SC_THREAD_PRIORITY_SCHEDULING: c_int = 79;
pub const _SC_THREAD_PRIO_INHERIT: c_int = 80;
pub const _SC_THREAD_PRIO_PROTECT: c_int = 81;
pub const _SC_THREAD_PROCESS_SHARED: c_int = 82;
pub const _SC_ATEXIT_MAX: c_int = 87;
pub const _SC_XOPEN_VERSION: c_int = 89;
pub const _SC_XOPEN_UNIX: c_int = 91;
pub const _SC_XOPEN_CRYPT: c_int = 92;
pub const _SC_XOPEN_ENH_I18N: c_int = 93;
pub const _SC_XOPEN_SHM: c_int = 94;
pub const _SC_2_CHAR_TERM: c_int = 95;
pub const _SC_2_UPE: c_int = 97;
pub const _SC_NZERO: c_int = 109;
pub const _SC_XOPEN_REALTIME: c_int = 130;
pub const _SC_XOPEN_REALTIME_THREADS: c_int = 131;
pub const _SC_ADVISORY_INFO: c_int = 132;
pub const _SC_CLOCK_SELECTION: c_int = 137;
pub const _SC_CPUTIME: c_int = 138;
pub const _SC_THREAD_CPUTIME: c_int = 139;
pub const _SC_READER_WRITER_LOCKS: c_int = 153;
pub const _SC_SPIN_LOCKS: c_int = 154;
pub const _SC_REGEXP: c_int = 155;
pub const _SC_SPAWN: c_int = 159;
pub const _SC_SPORADIC_SERVER: c_int = 160;
pub const _SC_THREAD_SPORADIC_SERVER: c_int = 161;
pub const _SC_TYPED_MEMORY_OBJECTS: c_int = 165;
pub const _SC_IPV6: c_int = 235;
pub const _SC_RAW_SOCKETS: c_int = 236;
pub const _SC_V7_ILP32_OFF32: c_int = 237;
pub const _SC_V7_ILP32_OFFBIG: c_int = 238;
pub const _SC_V7_LP64_OFF64: c_int = 239;
pub const _SC_V7_LPBIG_OFFBIG: c_int = 240;
pub const _SC_SS_REPL_MAX: c_int = 241;
pub const _SC_THREAD_ROBUST_PRIO_INHERIT: c_int = 247;
pub const _SC_THREAD_ROBUST_PRIO_PROTECT: c_int = 248;

const LEGACY_SC_NPROCESSORS_CONF: c_int = 57;
const LEGACY_SC_NPROCESSORS_ONLN: c_int = 58;
const LEGACY_SC_PHYS_PAGES: c_int = 59;
const LEGACY_SC_AVPHYS_PAGES: c_int = 60;
const LEGACY_SC_SIGQUEUE_MAX: c_int = 190;
const LEGACY_SC_REALTIME_SIGNALS: c_int = 191;

pub(super) fn sysconf_impl(name: c_int) -> c_long {
    let name = match name {
        LEGACY_SC_NPROCESSORS_CONF => _SC_NPROCESSORS_CONF,
        LEGACY_SC_NPROCESSORS_ONLN => _SC_NPROCESSORS_ONLN,
        LEGACY_SC_PHYS_PAGES => _SC_PHYS_PAGES,
        LEGACY_SC_AVPHYS_PAGES => _SC_AVPHYS_PAGES,
        LEGACY_SC_SIGQUEUE_MAX => _SC_SIGQUEUE_MAX,
        LEGACY_SC_REALTIME_SIGNALS => _SC_REALTIME_SIGNALS,
        name => name,
    };
    //TODO: Real values
    match name {
        // Bytes of argv and envp strings plus their pointers an exec takes.
        // The strings get their own mapping; the pointer arrays go on the
        // new 1 MiB stack, so allow a quarter of it, as Linux does with its
        // stack limit. 4096 left xargs and find -exec + no room at all.
        _SC_ARG_MAX => 256 * 1024,
        _SC_CHILD_MAX => 65536,
        _SC_CLK_TCK => 100,
        _SC_NGROUPS_MAX => limits::NGROUPS_MAX as c_long,
        _SC_OPEN_MAX => crate::header::unistd::open_max().into(),
        _SC_STREAM_MAX => 16,
        _SC_TZNAME_MAX => -1,
        _SC_VERSION => 200809,
        _SC_PAGESIZE => Sys::getpagesize().try_into().unwrap_or(-1),
        _SC_RE_DUP_MAX => 32767,
        _SC_IOV_MAX => limits::IOV_MAX as c_long,
        _SC_GETGR_R_SIZE_MAX => -1,
        _SC_GETPW_R_SIZE_MAX => -1,
        _SC_LOGIN_NAME_MAX => 256,
        _SC_TTY_NAME_MAX => 32,
        _SC_MONOTONIC_CLOCK => 200112,
        _SC_SEMAPHORES => 200112,
        _SC_BARRIERS => 202405,
        _SC_SHELL => 1,
        _SC_SHARED_MEMORY_OBJECTS => 200112,
        _SC_THREADS => 202405,
        _SC_THREAD_ATTR_STACKADDR => 202405,
        _SC_THREAD_ATTR_STACKSIZE => 202405,
        _SC_TIMEOUTS => 202405,
        _SC_TIMERS => 202405,
        _SC_SYMLOOP_MAX => -1,
        _SC_HOST_NAME_MAX => limits::HOST_NAME_MAX,
        _SC_NPROCESSORS_CONF => get_cpu_count().unwrap_or(None).unwrap_or(1),
        _SC_NPROCESSORS_ONLN => get_cpu_count().unwrap_or(None).unwrap_or(1),
        _SC_PHYS_PAGES => get_mem_stat().map(|s| s.f_blocks as c_long).unwrap_or(-1),
        _SC_AVPHYS_PAGES => get_mem_stat().map(|s| s.f_bfree as c_long).unwrap_or(-1),
        _SC_SIGQUEUE_MAX => 32,
        _SC_REALTIME_SIGNALS => 202405,

        // Options, the values of the <unistd.h> macros: a version where
        // relibc implements the option, -1 where it does not.
        _SC_JOB_CONTROL | _SC_SAVED_IDS | _SC_REGEXP => 1,
        _SC_FSYNC
        | _SC_MAPPED_FILES
        | _SC_MEMLOCK
        | _SC_MEMLOCK_RANGE
        | _SC_MEMORY_PROTECTION
        | _SC_CLOCK_SELECTION
        | _SC_CPUTIME
        | _SC_THREAD_CPUTIME
        | _SC_READER_WRITER_LOCKS
        | _SC_SPIN_LOCKS
        | _SC_SPAWN
        | _SC_THREAD_SAFE_FUNCTIONS
        | _SC_THREAD_PROCESS_SHARED
        | _SC_2_VERSION
        | _SC_2_C_BIND
        | _SC_2_CHAR_TERM => 200809,
        _SC_XOPEN_SHM => 1,
        _SC_XOPEN_VERSION => 700,
        _SC_V7_LP64_OFF64 if cfg!(target_pointer_width = "64") => 1,
        _SC_V7_ILP32_OFFBIG if cfg!(target_pointer_width = "32") => 1,
        _SC_PRIORITY_SCHEDULING
        | _SC_ASYNCHRONOUS_IO
        | _SC_PRIORITIZED_IO
        | _SC_SYNCHRONIZED_IO
        | _SC_MESSAGE_PASSING
        | _SC_ADVISORY_INFO
        | _SC_SPORADIC_SERVER
        | _SC_THREAD_SPORADIC_SERVER
        | _SC_TYPED_MEMORY_OBJECTS
        | _SC_IPV6
        | _SC_RAW_SOCKETS
        | _SC_THREAD_PRIORITY_SCHEDULING
        | _SC_THREAD_PRIO_INHERIT
        | _SC_THREAD_PRIO_PROTECT
        | _SC_THREAD_ROBUST_PRIO_INHERIT
        | _SC_THREAD_ROBUST_PRIO_PROTECT
        | _SC_2_C_DEV
        | _SC_2_FORT_DEV
        | _SC_2_FORT_RUN
        | _SC_2_SW_DEV
        | _SC_2_LOCALEDEF
        | _SC_2_UPE
        | _SC_XOPEN_UNIX
        | _SC_XOPEN_CRYPT
        | _SC_XOPEN_ENH_I18N
        | _SC_XOPEN_REALTIME
        | _SC_XOPEN_REALTIME_THREADS
        | _SC_V7_ILP32_OFF32
        | _SC_V7_ILP32_OFFBIG
        | _SC_V7_LP64_OFF64
        | _SC_V7_LPBIG_OFFBIG => -1,

        // Limits. -1 without an error: no fixed limit, or the facility is
        // missing (asynchronous I/O, message queues).
        _SC_ATEXIT_MAX => 32,
        _SC_BC_BASE_MAX => limits::BC_BASE_MAX,
        _SC_BC_DIM_MAX => limits::BC_DIM_MAX,
        _SC_BC_SCALE_MAX => limits::BC_SCALE_MAX,
        _SC_BC_STRING_MAX => limits::BC_STRING_MAX,
        _SC_COLL_WEIGHTS_MAX => limits::COLL_WEIGHTS_MAX,
        _SC_EXPR_NEST_MAX => limits::EXPR_NEST_MAX,
        _SC_LINE_MAX => limits::LINE_MAX,
        _SC_NZERO => limits::NZERO,
        _SC_DELAYTIMER_MAX => c_int::MAX.into(),
        _SC_RTSIG_MAX => (signal::SIGRTMAX - signal::SIGRTMIN + 1) as c_long,
        _SC_SEM_VALUE_MAX => semaphore::SEM_VALUE_MAX as c_long,
        _SC_THREAD_DESTRUCTOR_ITERATIONS => limits::PTHREAD_DESTRUCTOR_ITERATIONS,
        _SC_THREAD_KEYS_MAX => limits::PTHREAD_KEYS_MAX,
        _SC_THREAD_STACK_MIN => limits::PTHREAD_STACK_MIN,
        _SC_MQ_PRIO_MAX => limits::MQ_PRIO_MAX,
        _SC_AIO_LISTIO_MAX
        | _SC_AIO_MAX
        | _SC_AIO_PRIO_DELTA_MAX
        | _SC_MQ_OPEN_MAX
        | _SC_SEM_NSEMS_MAX
        | _SC_TIMER_MAX
        | _SC_THREAD_THREADS_MAX
        | _SC_SS_REPL_MAX => -1,
        _ => {
            platform::ERRNO.set(errno::EINVAL);
            -1
        }
    }
}

pub fn get_cpu_count() -> Result<Option<c_long>, Errno> {
    // As long as CPUs: entry is in the first line, this is safe
    let mut buffer = [0u8; 128];
    let mut file = File::open(c"/scheme/sys/cpu".into(), fcntl::O_RDONLY)?;

    let bytes_read = file
        .read(&mut buffer)
        .map_err(|_| Errno(errno::EIO).sync())?;

    let contents =
        str::from_utf8(&buffer[..bytes_read]).map_err(|_| Errno(errno::EINVAL).sync())?;
    Ok(contents
        .lines()
        .find(|line| line.starts_with("CPUs:"))
        .and_then(|line| line.split(':').nth(1))
        .and_then(|num_str| num_str.trim().parse::<c_long>().ok()))
}

pub fn get_mem_stat() -> Result<sys_statvfs::statvfs, Errno> {
    let fd = Sys::open(c"/scheme/memory".into(), fcntl::O_PATH, 0)?;
    let mut buf = sys_statvfs::statvfs::default();
    let res = Sys::fstatvfs(fd, Out::from_mut(&mut buf));
    if let Ok(()) = Sys::close(fd) {}; // TODO handle error
    res?;
    Ok(buf)
}
