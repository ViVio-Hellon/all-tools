//! 点2 のうち、PC の仕組みをじかに使う所: プロセスの見分け(どの OS でも)と、クリップボードの絵(Windows だけ)
#![allow(non_snake_case)]
mod common;

use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use alltools_biz::inspection::out::Out;
use alltools_biz::inspection::proc::{identity, is_same, terminate_verified, wait_for_exit, Registry};
use common::*;

fn python() -> Command {
    Command::new(if cfg!(windows) { "python" } else { "python3" })
}

fn sleeper() -> Child {
    python().args(["-c", "import time; print(1, flush=True); time.sleep(60)"]).stdout(Stdio::null()).spawn().unwrap()
}

/// 無い・名前が使えない・途中がファイル、のときに OS が返す番号が、Python と同じか(「無い」と「読めない」を分けるもと)
#[test]
fn 無いときの番号がPythonと同じ() {
    let root = Temp::new("biz_stat");
    std::fs::write(root.0.join("紙"), "x").unwrap();
    let names = ["無い", "無い/下", "紙/下", "\"c.sqlite3", "無い/\"c.sqlite3", "a?b", "無い/a?b"].map(|n| root.0.join(n));
    let code = "import os, sys\nfor p in sys.stdin.buffer.read().decode('utf-8').split('\\n'):\n    try: os.stat(p); print(0)\n    except OSError as e: print(getattr(e, 'winerror', None) or e.errno)";
    let mut child = python().args(["-c", code]).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
    let text = names.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), text.as_bytes()).unwrap();
    let seen = String::from_utf8(child.wait_with_output().unwrap().stdout).unwrap();
    let ours: Vec<String> = names.iter().map(|p| std::fs::metadata(p).err().and_then(|e| e.raw_os_error()).unwrap_or(0).to_string()).collect();
    assert_eq!(seen.lines().collect::<Vec<_>>(), ours, "{names:?}");
}

/// Python の `core.process_tracking` が見る作成時刻と同じか(控えのファイルは2つの版で使い回す)
#[test]
fn プロセスを取り違えずに止める() {
    let mut child = sleeper();
    let me = identity(child.id()).expect("居る");
    let code = "import sys; sys.path.insert(0, sys.argv[1]); from core import process_tracking as p; print(p.get_process_identity(int(sys.argv[2])).create_time)";
    let seen = python().args(["-c", code]).arg(repo().join("tools/inspection")).arg(child.id().to_string()).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&seen.stdout).trim(), me.created.unwrap().to_string(), "{}", String::from_utf8_lossy(&seen.stderr));

    assert!(is_same(me.pid, me.created) && !is_same(me.pid, me.created.map(|c| c + 1)) && !is_same(me.pid, None));
    assert!(!wait_for_exit(&me, Duration::from_millis(200)));
    // 作成時刻か名前が違えば触らない
    assert!(terminate_verified(me.pid, me.created.map(|c| c + 1), &[]));
    assert!(terminate_verified(me.pid, me.created, &["excel.exe"]));
    assert!(child.try_wait().unwrap().is_none(), "別のものとして扱ったのに止まった");
    let root = Temp::new("biz_proc");
    let registry = Registry::new(root.0.join("tracked_processes.json"), Arc::new(Out::new(|_| ())));
    registry.add(&me, "Excel");
    assert_eq!(registry.entries().len(), 1);
    if cfg!(windows) {
        registry.cleanup("試験");
        assert!(child.try_wait().unwrap().is_none(), "Excel・Word・cscript でないものは止めない");
    }
    let killer = std::thread::spawn(move || terminate_verified(me.pid, me.created, &[]));
    child.wait().unwrap();
    assert!(killer.join().unwrap());
}

#[cfg(windows)]
mod clip {
    use std::io::{BufRead, BufReader};

    use alltools_biz::inspection::picture::{emf_to_png, read_clipboard, sequence_number, Trouble};

    use super::*;

    fn tool() -> Command {
        let mut c = python();
        c.arg(repo().join("src-tauri/biz/tests/clip_windows.py")).env("PYTHONIOENCODING", "utf-8");
        c
    }

    fn put(kind: &str, copy: &std::path::Path) -> Child {
        let mut child = tool().args(["put", kind]).arg(copy).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        assert_eq!(line.trim(), "ok");
        child
    }

    fn same(source: &str, png: &std::path::Path) {
        let out = tool().args(["same", source]).arg(png).output().unwrap();
        assert!(out.status.success(), "{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        println!("{}", String::from_utf8_lossy(&out.stdout).trim());
    }

    #[test]
    fn クリップボードの絵がPythonと同じ画素() {
        let root = Temp::new("biz_clip");
        let (emf, png) = (root.0.join("x.emf"), root.0.join("x.png"));
        for kind in ["emf", "bitmap"] {
            let before = sequence_number();
            let mut child = put(kind, &emf);
            assert_ne!(before, sequence_number());
            // 新しくコピーされていなければ使わない。持ち主が違えば、その場で断る
            assert!(matches!(read_clipboard(2.0, 3200, sequence_number(), None), Err(Trouble::Failed(_))));
            assert!(matches!(read_clipboard(2.0, 3200, before, Some(4)), Err(Trouble::Taken(_))));
            let got = read_clipboard(2.0, 3200, before, Some(child.id())).unwrap_or_else(|e| panic!("{}", e.text()));
            assert_eq!(got.format, kind);
            std::fs::write(&png, &got.png).unwrap();
            same("clip", &png);
            drop(child.stdin.take());
            child.wait().unwrap();
        }
        // Word の1ページ目(EMF のバイト列)
        let got = emf_to_png(&std::fs::read(&emf).unwrap(), 2.0, 3200).unwrap_or_else(|e| panic!("{}", e.text()));
        std::fs::write(&png, &got.png).unwrap();
        same(&emf.display().to_string(), &png);
    }
}
