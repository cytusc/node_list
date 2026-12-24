//! Runtime facts used by the service-status payloads.
//!
//! `VmHWM` is the high-water mark since process start, which is exactly what
//! the 2C2G acceptance check needs: it catches a transient batch peak even
//! after the kernel has exited.

#[cfg(target_os = "linux")]
pub fn peak_rss_mb() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    parse_vm_hwm(&status)
}

#[cfg(not(target_os = "linux"))]
pub fn peak_rss_mb() -> u64 {
    // Windows/macOS are development hosts; the deployed target is Linux.
    0
}

#[cfg(target_os = "linux")]
fn parse_vm_hwm(status: &str) -> u64 {
    for line in status.lines() {
        let Some(value) = line.strip_prefix("VmHWM:") else {
            continue;
        };
        let Some(kb) = value
            .split_whitespace()
            .next()
            .and_then(|v| v.parse::<u64>().ok())
        else {
            continue;
        };
        return kb / 1024;
    }
    0
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::parse_vm_hwm;

    #[test]
    fn parses_peak_rss() {
        assert_eq!(
            parse_vm_hwm("Name:\tnode-liveness\nVmHWM:\t230456 kB\n"),
            225
        );
        assert_eq!(parse_vm_hwm("VmRSS:\t12 kB\n"), 0);
    }
}
