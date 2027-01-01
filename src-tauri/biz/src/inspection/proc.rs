//! こちらが起動した Excel・Word・cscript の記録と後片付け。元: `core/process_tracking.py`。
//!
//! Excel は VBScript から COM で起動するので cscript の子にならず、cscript を止めても残る。
//! **PID と作成時刻**を `runtime/tracked_processes.json` に残し、終わらなければ**その PID だけ**を止める
//! (作成時刻まで照合するのは、利用者が自分で開いている Excel を巻き添えにしないため)

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::Duration;

use chrono::Local;
use serde_json::{json, Value as J};

use super::out::Out;
use super::words::file_of;
use crate::pyjson::dumps_indent;
use crate::pyos::{error_text, os_text, replace, unique, with_suffix};
use crate::pypath::confirmed_missing;

const NAME: &str = "app.excel";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    pub pid: u32,
    /// Windows: FILETIME(100ns)、Linux: 起動からの刻み
    pub created: Option<u64>,
    pub exe: String,
}

pub fn is_same(pid: u32, created: Option<u64>) -> bool {
    // 作成時刻で確かめられないものは「同じ」とみなさない
    created.is_some() && os::identity(pid).is_some_and(|i| i.created == created)
}

pub use os::{identity, pid_from_hwnd};

/// そのプロセスの窓(種類・題名・中の文)。**応答しない Excel / Word が何を出していたか**を残す
pub fn window_texts(pid: u32) -> Vec<String> {
    os::window_texts(pid, 8)
}

/// 終わるのを待つ。終わっていれば(別のプロセスになっていても)true
pub fn wait_for_exit(who: &Identity, limit: Duration) -> bool {
    !is_same(who.pid, who.created) || os::wait_exit(who.pid, limit)
}

/// PID・作成時刻・実行ファイル名が全部合うときだけ止める。居ない状態になれば true
pub fn terminate_verified(pid: u32, created: Option<u64>, allowed: &[&str]) -> bool {
    let Some(now) = os::identity(pid) else {
        return true;
    };
    let exe = file_of(&now.exe).to_lowercase();
    if created.is_none() || now.created != created || (!allowed.is_empty() && !exe.is_empty() && !allowed.contains(&exe.as_str())) {
        return true; // 別のプロセスなので触らない
    }
    os::terminate(pid);
    os::wait_exit(pid, Duration::from_secs(5))
}

pub struct Registry {
    path: PathBuf,
    out: Arc<Out>,
    lock: Mutex<()>,
}

impl Registry {
    pub fn new(path: PathBuf, out: Arc<Out>) -> Self {
        Self { path, out, lock: Mutex::new(()) }
    }

    /// 記録の中身。**無ければ空、あるのに読めなければ Err**(空とみなして書き直すと、ほかの記録が消える)
    fn load(&self) -> Result<Vec<J>, String> {
        let mut last = String::new();
        for turn in 0..3 {
            if turn > 0 {
                sleep(Duration::from_millis(50));
            }
            match std::fs::read_to_string(&self.path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound && confirmed_missing(&self.path) => return Ok(Vec::new()),
                Err(e) => last = crate::pyos::open_text(&e, &self.path),
                Ok(text) => match serde_json::from_str(&text) {
                    Ok(J::Array(list)) => return Ok(list),
                    Ok(_) => return self.set_aside("中身の形が違います"),
                    Err(e) if turn == 2 => return self.set_aside(&e.to_string()),
                    Err(e) => last = e.to_string(),
                },
            }
        }
        Err(format!("{}: {last}", self.path.display()))
    }

    /// 中身が本当に壊れている。脇へ移して(消さない)空から始める
    fn set_aside(&self, why: &str) -> Result<Vec<J>, String> {
        let aside = with_suffix(&self.path, &format!(".broken-{}", Local::now().format("%Y%m%d%H%M%S")));
        std::fs::rename(&self.path, &aside).map_err(|e| format!("{}: 壊れていて、脇へも移せません({why} / {e})", self.path.display()))?;
        self.out.warn(NAME, format!("起動した処理の記録が壊れていたため、脇へ移して空から始めます: {}({why})", aside.display()));
        Ok(Vec::new())
    }

    fn save(&self, entries: &[J]) {
        let write = || -> io::Result<()> {
            if let Some(dir) = self.path.parent() {
                std::fs::create_dir_all(dir)?;
            }
            // 書きかけの名前は毎回分ける(stop.bat が同時に片付けることがある)
            let tmp = with_suffix(&self.path, &format!(".{}.tmp", unique()));
            std::fs::write(&tmp, os_text(&dumps_indent(&J::Array(entries.to_vec()), 1)))?;
            replace(&tmp, &self.path, 6, Duration::from_millis(100))
        };
        if let Err(e) = write() {
            self.out.warn(NAME, format!("起動した処理を記録できません: {}", error_text(&e, &self.path)));
        }
    }

    fn change(&self, what: &str, edit: impl FnOnce(&mut Vec<J>)) {
        let _one = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        match self.load() {
            Err(e) => self.out.warn(NAME, format!("起動した処理の記録を読めないため、{what}(記録は書き換えません): {e}")),
            Ok(mut list) => {
                let before = list.clone();
                edit(&mut list);
                if list != before {
                    self.save(&list);
                }
            }
        }
    }

    pub fn add(&self, who: &Identity, label: &str) {
        let me = std::process::id();
        self.change(&format!("pid={}({label})を記録に足しません", who.pid), |list| {
            list.retain(|e| e["pid"] != who.pid);
            list.push(json!({
                "pid": who.pid, "create_time": who.created, "exe": who.exe, "label": label,
                "registered_at": Local::now().format("%Y-%m-%dT%H:%M:%S").to_string(),
                "owner_pid": me, "owner_create_time": os::identity(me).and_then(|i| i.created),
            }));
        });
    }

    pub fn remove(&self, pid: u32) {
        self.change(&format!("pid={pid} を記録から外しません"), |list| list.retain(|e| e["pid"] != pid));
    }

    pub fn entries(&self) -> Vec<J> {
        self.load().unwrap_or_default()
    }

    /// 記録したもののうち、まだ残っているものを止める。止めた数
    pub fn cleanup(&self, reason: &str) -> usize {
        let allowed: &[&str] = if cfg!(windows) { &["excel.exe", "winword.exe", "cscript.exe"] } else { &[] };
        let mut cleaned = 0;
        self.change(&format!("残った処理を片付けません({reason}。次の起動・終了で片付けます)"), |list| list.retain(|e| {
            let pid = |k: &str| e[k].as_u64().and_then(|p| u32::try_from(p).ok()).filter(|p| *p > 0);
            if let Some(owner) = pid("owner_pid").filter(|o| *o != std::process::id()) {
                if is_same(owner, e["owner_create_time"].as_u64()) {
                    return true; // まだ動いているほかのアプリのもの。触らない
                }
            }
            if let Some(pid) = pid("pid").filter(|p| is_same(*p, e["create_time"].as_u64())) {
                let ok = terminate_verified(pid, e["create_time"].as_u64(), allowed);
                cleaned += 1;
                self.out.warn(NAME, format!("残留プロセスを終了しました pid={pid} label={} 理由={reason} 結果={}",
                                            e["label"].as_str().unwrap_or(""), if ok { "成功" } else { "失敗" }));
            }
            false
        }));
        cleaned
    }
}

/// 既定のプリンター。Excel は起動したときの既定のプリンターへ印刷する
pub fn default_printer() -> String {
    os::default_printer()
}

/// PATH の中のプログラム
pub fn which(name: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?).map(|d| d.join(name)).find(|p| Path::is_file(p))
}

#[cfg(windows)]
mod os {
    use std::ffi::c_void;
    use std::time::Duration;

    use super::Identity;

    type Handle = *mut c_void;
    type Visit = extern "system" fn(Handle, isize) -> i32;

    #[link(name = "kernel32")]
    extern "system" {
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> Handle;
        fn CloseHandle(h: Handle) -> i32;
        fn GetProcessTimes(h: Handle, c: *mut u64, e: *mut u64, k: *mut u64, u: *mut u64) -> i32;
        fn QueryFullProcessImageNameW(h: Handle, flags: u32, name: *mut u16, size: *mut u32) -> i32;
        fn WaitForSingleObject(h: Handle, ms: u32) -> u32;
        fn TerminateProcess(h: Handle, code: u32) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        fn GetWindowThreadProcessId(w: Handle, pid: *mut u32) -> u32;
        fn EnumWindows(f: Visit, data: isize) -> i32;
        fn EnumChildWindows(w: Handle, f: Visit, data: isize) -> i32;
        fn IsWindowVisible(w: Handle) -> i32;
        fn GetClassNameW(w: Handle, name: *mut u16, max: i32) -> i32;
        fn SendMessageTimeoutW(w: Handle, msg: u32, wp: usize, lp: isize, flags: u32, ms: u32, result: *mut usize) -> isize;
    }
    #[link(name = "winspool")]
    extern "system" {
        fn GetDefaultPrinterW(name: *mut u16, size: *mut u32) -> i32;
    }

    const TERMINATE: u32 = 0x0001;
    const QUERY: u32 = 0x1000;
    const SYNCHRONIZE: u32 = 0x0010_0000;

    struct Open(Handle);

    impl Open {
        fn new(pid: u32, access: u32) -> Option<Self> {
            let h = unsafe { OpenProcess(access, 0, pid) };
            (!h.is_null()).then_some(Self(h))
        }
        fn ended(&self, limit: Duration) -> bool {
            unsafe { WaitForSingleObject(self.0, limit.as_millis().min(0xFFFF_FFFE) as u32) == 0 }
        }
    }

    impl Drop for Open {
        fn drop(&mut self) {
            unsafe { CloseHandle(self.0) };
        }
    }

    fn text(buf: &[u16]) -> String {
        String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0).unwrap_or(buf.len())])
    }

    pub fn identity(pid: u32) -> Option<Identity> {
        let p = Open::new(pid, QUERY | SYNCHRONIZE)?;
        if p.ended(Duration::ZERO) {
            return None;
        }
        let mut t = [0u64; 4];
        let [c, e, k, u] = &mut t;
        let created = (unsafe { GetProcessTimes(p.0, c, e, k, u) } != 0).then_some(*c);
        let (mut buf, mut size) = ([0u16; 1024], 1024);
        let named = unsafe { QueryFullProcessImageNameW(p.0, 0, buf.as_mut_ptr(), &mut size) } != 0;
        Some(Identity { pid, created, exe: if named { text(&buf) } else { String::new() } })
    }

    pub fn wait_exit(pid: u32, limit: Duration) -> bool {
        Open::new(pid, SYNCHRONIZE).is_none_or(|p| p.ended(limit))
    }

    pub fn terminate(pid: u32) {
        if let Some(p) = Open::new(pid, TERMINATE | SYNCHRONIZE) {
            unsafe { TerminateProcess(p.0, 1) };
        }
    }

    pub fn pid_from_hwnd(hwnd: i64) -> Option<u32> {
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(hwnd as isize as Handle, &mut pid) };
        (pid != 0).then_some(pid)
    }

    pub fn default_printer() -> String {
        let mut size = 0;
        unsafe { GetDefaultPrinterW(std::ptr::null_mut(), &mut size) };
        let mut buf = vec![0u16; size as usize];
        if size > 0 && unsafe { GetDefaultPrinterW(buf.as_mut_ptr(), &mut size) } != 0 { text(&buf) } else { String::new() }
    }

    extern "system" fn collect(w: Handle, list: isize) -> i32 {
        // list は、下の呼び出しのあいだだけ生きている一覧
        unsafe { (*(list as *mut Vec<Handle>)).push(w) };
        1
    }

    fn class(w: Handle) -> String {
        let mut buf = [0u16; 256];
        unsafe { GetClassNameW(w, buf.as_mut_ptr(), 256) };
        text(&buf)
    }

    /// ほかのプロセスの窓・部品の文字(WM_GETTEXT。固まっていれば待たない)
    fn caption(w: Handle) -> String {
        const WM_GETTEXT: u32 = 0x000D;
        const ABORT_IF_HUNG: u32 = 0x0002;
        let (mut buf, mut done) = ([0u16; 512], 0);
        let ok = unsafe { SendMessageTimeoutW(w, WM_GETTEXT, 512, buf.as_mut_ptr() as isize, ABORT_IF_HUNG, 300, &mut done) };
        if ok != 0 { text(&buf).trim().into() } else { String::new() }
    }

    /// 題名があっても手がかりにならない裏方の窓
    const QUIET: [&str; 7] = ["OleMainThreadWndClass", "MSCTFIME UI", "IME", "CicMarshalWndClass", "OfficePowerManagerWindow",
                              "GDI+ Hook Window Class", "MSO_BORDEREFFECT_WINDOW_CLASS"];

    pub fn window_texts(pid: u32, limit: usize) -> Vec<String> {
        let mut tops: Vec<Handle> = Vec::new();
        unsafe { EnumWindows(collect, &mut tops as *mut _ as isize) };
        let mut found = Vec::new();
        for w in tops.into_iter().filter(|w| pid_from_hwnd(*w as i64) == Some(pid)) {
            let (class, title) = (class(w), caption(w));
            let visible = unsafe { IsWindowVisible(w) } != 0;
            let dialog = ["#32770", "bosa_sdm", "NUIDialog"].iter().any(|p| class.starts_with(p));
            if !(visible || dialog || (!title.is_empty() && !QUIET.contains(&class.as_str()))) {
                continue;
            }
            let mut children: Vec<Handle> = Vec::new();
            unsafe { EnumChildWindows(w, collect, &mut children as *mut _ as isize) };
            let mut texts: Vec<String> = Vec::new();
            for c in children {
                let t = caption(c);
                if !t.is_empty() && !texts.contains(&t) {
                    texts.push(t);
                }
                if texts.len() >= 12 {
                    break;
                }
            }
            let mut line = format!("[{class}{}] {title}", if visible { "" } else { "・隠れている" }).trim().to_string();
            if !texts.is_empty() {
                line += &format!(" : {}", texts.join(" | "));
            }
            let rank = if dialog { 0 } else if visible { 1 } else { 2 };
            found.push((rank, line.chars().take(400).collect::<String>()));
        }
        // 確認の窓を先に(手がかりになるのはそれ)
        found.sort_by_key(|(rank, _)| *rank);
        found.into_iter().take(limit).map(|(_, line)| line).collect()
    }
}

#[cfg(not(windows))]
mod os {
    use std::time::{Duration, Instant};

    use super::Identity;

    extern "C" {
        fn kill(pid: i32, sig: i32) -> i32;
    }

    pub fn identity(pid: u32) -> Option<Identity> {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
        // 名前に空白があってもよいように、最後の ')' より後ろを分ける
        let fields: Vec<&str> = stat[stat.rfind(')')? + 2..].split_whitespace().collect();
        if fields.first() == Some(&"Z") {
            return None;
        }
        let exe = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_string();
        Some(Identity { pid, created: fields.get(19).and_then(|t| t.parse().ok()), exe })
    }

    pub fn wait_exit(pid: u32, limit: Duration) -> bool {
        let end = Instant::now() + limit;
        while identity(pid).is_some() {
            if Instant::now() >= end {
                return false;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        true
    }

    pub fn terminate(pid: u32) {
        if let Ok(pid) = i32::try_from(pid) {
            unsafe { kill(pid, 15) };
        }
    }

    pub fn pid_from_hwnd(_: i64) -> Option<u32> {
        None
    }

    pub fn window_texts(_: u32, _: usize) -> Vec<String> {
        Vec::new()
    }

    pub fn default_printer() -> String {
        String::new()
    }
}
