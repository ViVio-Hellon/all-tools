//! プロセスまわり(OS を直に呼ぶ所はここに集める)。

pub use alltools_biz::process::{kill, started};

/// 自分の標準入出力を、これから起こす子へ引き継がせない。
///
/// ランチャーは exe の標準出力をパイプで読む。Windows では引き継げる取っ手が子(Python)にも
/// 渡るので、そのままだと契約の標準出力を Python が握り続けてしまう
pub fn keep_std_handles_private() {
    #[cfg(windows)]
    unsafe {
        for n in [-10i32, -11, -12] {
            let h = win::GetStdHandle(n as u32);
            if !h.is_null() && h as isize != -1 {
                win::SetHandleInformation(h, 1, 0); // HANDLE_FLAG_INHERIT を外す
            }
        }
    }
}

/// 標準出力がどこにもつながっていないときだけ、呼び出し元のコンソールへ書けるようにする。
/// パイプ・ファイルにつながっているとき(ランチャー・bat)は、それをそのまま使う(契約 §10)
pub fn attach_console() {
    #[cfg(windows)]
    unsafe {
        let h = win::GetStdHandle(-11i32 as u32);
        if h.is_null() || h as isize == -1 {
            win::AttachConsole(u32::MAX); // 親のコンソール
        }
    }
}

/// 人がキーを押して答えられる窓から呼ばれたか(stop.bat の「強制終了しますか」を出してよいか)。
///
/// ランチャーなどが窓を出さずに呼んだとき、質問を出すと誰も答えられずに止まり続ける
#[cfg(windows)]
pub fn can_ask() -> bool {
    unsafe {
        win::AttachConsole(u32::MAX);
        let window = win::GetConsoleWindow();
        if window.is_null() {
            return false; // コンソールが無い・窓なしで起こされた
        }
        // ふつうのコンソールの窓が隠れている(ウィンドウ非表示で起こされた)。
        // Windows Terminal の下では別の種類の見えない窓になるので、種類も見る
        let mut name = [0u16; 64];
        let n = win::GetClassNameW(window, name.as_mut_ptr(), 64).max(0) as usize;
        if String::from_utf16_lossy(&name[..n]) == "ConsoleWindowClass" && win::IsWindowVisible(window) == 0 {
            return false;
        }
        // 標準入力が差し替えられていない(キーボードのまま)
        let input = win::GetStdHandle(-10i32 as u32);
        let mut mode = 0u32;
        input.is_null() || input as isize == -1 || win::GetConsoleMode(input, &mut mode) != 0
    }
}

#[cfg(not(windows))]
pub fn can_ask() -> bool {
    use std::io::IsTerminal;
    std::io::stdin().is_terminal()
}

/// 窓がまだ無いときの知らせ。ランチャー管理下と、押す人のいない自動の確認では出さない
pub fn notice(text: &str) {
    crate::logs::info(&format!("知らせ: {text}"));
    if crate::control::launcher() || std::env::var_os("ALLTOOLS_QUIET").is_some() {
        return;
    }
    #[cfg(windows)]
    unsafe {
        let wide = |s: &str| s.encode_utf16().chain(std::iter::once(0)).collect::<Vec<u16>>();
        let (t, c) = (wide(text), wide(&crate::config::display_name()));
        win::MessageBoxW(std::ptr::null_mut(), t.as_ptr(), c.as_ptr(), 0x40);
    }
    #[cfg(not(windows))]
    crate::control::out_line(text);
}

#[cfg(windows)]
mod win {
    use std::ffi::c_void;
    pub type Handle = *mut c_void;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetStdHandle(n: u32) -> Handle;
        pub fn SetHandleInformation(h: Handle, mask: u32, flags: u32) -> i32;
        pub fn AttachConsole(pid: u32) -> i32;
        pub fn GetConsoleWindow() -> Handle;
        pub fn GetConsoleMode(h: Handle, mode: *mut u32) -> i32;
    }
    #[link(name = "user32")]
    extern "system" {
        pub fn IsWindowVisible(w: Handle) -> i32;
        pub fn GetClassNameW(w: Handle, name: *mut u16, max: i32) -> i32;
        pub fn MessageBoxW(w: Handle, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }
}
