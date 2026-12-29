//! Only used by benchmark processes. Call after allocating the input and
//! any reusable output, before starting the thread pool or the timer.
#![forbid(unsafe_code)]

pub fn lock_buffers(bytes: usize) {
    if std::env::var_os("SHIORI_MLOCK").is_none() {
        return;
    }
    #[cfg(target_os = "linux")]
    {
        use rustix::mm::{MlockAllFlags, mlockall};
        mlockall(MlockAllFlags::CURRENT).expect("mlockall failed, check ulimit -l");
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let kib: usize = status
            .lines()
            .find_map(|s| s.strip_prefix("VmLck:"))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .parse()
            .unwrap();
        assert!(kib >= bytes.div_ceil(1024), "input is not fully locked");
        println!("locked_kib={kib} buffers_bytes={bytes}");
    }
    #[cfg(not(target_os = "linux"))]
    panic!("SHIORI_MLOCK requires Linux ({bytes} bytes requested)");
}
