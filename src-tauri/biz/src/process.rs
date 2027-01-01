//! ほかのプログラムの様子(OS を直に呼ぶ)。番号は使い回されるので、起動時刻と組で本人かを確かめる

/// 起動時刻(OS の値そのまま)。動いていなければ `None`。
/// 番号は使い回されるので、必ずこの値と組で本人かを確かめる
#[cfg(windows)]
pub fn started(pid: u32) -> Option<u64> {
    unsafe {
        let h = win::OpenProcess(0x1000, 0, pid); // PROCESS_QUERY_LIMITED_INFORMATION
        if h.is_null() {
            return None;
        }
        let (mut c, mut e, mut k, mut u, mut code) = (0u64, 0u64, 0u64, 0u64, 0u32);
        let ok = win::GetProcessTimes(h, &mut c, &mut e, &mut k, &mut u) != 0;
        let alive = win::GetExitCodeProcess(h, &mut code) != 0 && code == 259; // STILL_ACTIVE
        win::CloseHandle(h);
        (ok && alive).then_some(c)
    }
}

#[cfg(not(windows))]
pub fn started(pid: u32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let fields: Vec<&str> = stat.rsplit_once(')')?.1.split_whitespace().collect();
    if fields.first() == Some(&"Z") {
        return None; // 終わったが親が片付けていない
    }
    fields.get(19)?.parse().ok()
}

/// 落とす(--stop --force で答えなかったときだけ。本人かは呼ぶ側が確かめる)
#[cfg(windows)]
pub fn kill(pid: u32) -> bool {
    unsafe {
        let h = win::OpenProcess(0x0001, 0, pid); // PROCESS_TERMINATE
        if h.is_null() {
            return false;
        }
        let ok = win::TerminateProcess(h, 1) != 0;
        win::CloseHandle(h);
        ok
    }
}

#[cfg(not(windows))]
pub fn kill(pid: u32) -> bool {
    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }
    unsafe { kill(pid as i32, 9) == 0 }
}

/// 起動時刻をエポック秒に(Python の側の錠・印に書いてある形)
pub fn started_epoch(pid: u32) -> Option<f64> {
    let at = started(pid)? as f64;
    #[cfg(windows)]
    return Some(at / 1e7 - 11_644_473_600.0);
    #[cfg(not(windows))]
    {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        let boot: f64 = stat.lines().find_map(|l| l.strip_prefix("btime "))?.trim().parse().ok()?;
        Some(boot + at / 100.0) // 1秒は100刻み(Linux の USER_HZ)
    }
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    pub type Handle = *mut c_void;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        pub fn GetProcessTimes(h: Handle, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        pub fn GetExitCodeProcess(h: Handle, code: *mut u32) -> i32;
        pub fn TerminateProcess(h: Handle, code: u32) -> i32;
        pub fn CloseHandle(h: Handle) -> i32;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 自分は動いていて_終わった子は居ない() {
        assert!(started(std::process::id()).is_some());
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
        let at = started_epoch(std::process::id()).unwrap();
        assert!((now - 3600.0..now + 3.0).contains(&at), "{at} {now}");
        let mut child = std::process::Command::new(if cfg!(windows) { "whoami" } else { "true" })
            .stdout(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let pid = child.id();
        child.wait().unwrap();
        drop(child);
        assert!(started(pid).is_none());
    }
}
