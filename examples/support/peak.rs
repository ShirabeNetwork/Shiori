// After exec, VmHWM describes this executable's own memory use.
pub fn report_peak() {
    #[cfg(target_os = "linux")]
    if std::env::var_os("SHIORI_RSS").is_some() {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let kib = status
            .lines()
            .find_map(|s| s.strip_prefix("VmHWM:"))
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap();
        print!("peak_kib={kib} ");
    }
}
