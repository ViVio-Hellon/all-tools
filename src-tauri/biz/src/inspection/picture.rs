//! クリップボードの絵・Word の1ページ目(拡張メタファイル)を PNG にする。元: `clipboard_image.py` `png_encoder.py`。
//!
//! 拡張メタファイル(高解像度)を先に、無ければビットマップ。Excel の CopyPicture は遅れて絵を
//! 作ることがあるので、Excel が起動しているあいだ(VBScript が待っているあいだ)に呼ぶ

use std::io::Write;

/// 絵にできなかった理由
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Trouble {
    Failed(String),
    /// クリップボードの中身が、こちらの Excel・Word が置いたものではない。**読まずに**コピーし直させる
    /// (ほかの人の Ctrl+C を、点検表のプレビューとして出さない)
    Taken(String),
}

impl Trouble {
    pub fn text(&self) -> &str {
        match self {
            Trouble::Failed(t) | Trouble::Taken(t) => t,
        }
    }
}

fn failed<T>(why: impl Into<String>) -> Result<T, Trouble> {
    Err(Trouble::Failed(why.into()))
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub png: Vec<u8>,
    /// `emf` / `bitmap`
    pub format: &'static str,
    pub width: u32,
    pub height: u32,
}

/// B,G,R,X の画素(上の行から)を PNG にする
pub fn encode_bgrx(width: u32, height: u32, bgrx: &[u8]) -> Vec<u8> {
    let stride = width as usize * 4;
    let mut raw = Vec::with_capacity((width as usize * 3 + 1) * height as usize);
    for row in bgrx.chunks_exact(stride).take(height as usize) {
        raw.push(0);
        for p in row.chunks_exact(4) {
            raw.extend([p[2], p[1], p[0]]);
        }
    }
    let mut packed = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
    packed.write_all(&raw).expect("メモリへ書く");
    let mut head = Vec::from(width.to_be_bytes());
    head.extend(height.to_be_bytes());
    head.extend([8, 2, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (tag, data) in [(b"IHDR", head), (b"IDAT", packed.finish().expect("メモリへ書く")), (b"IEND", Vec::new())] {
        out.extend((data.len() as u32).to_be_bytes());
        let mut crc = flate2::Crc::new();
        crc.update(tag);
        crc.update(&data);
        out.extend(tag);
        out.extend(data);
        out.extend(crc.sum().to_be_bytes());
    }
    out
}

const MAX_TOTAL_PIXELS: f64 = 40_000_000.0;

/// 拡大率と上限から、描く大きさを決める
#[cfg_attr(not(windows), allow(dead_code))]
fn fit(width: f64, height: f64, scale: f64, max_pixels: u32) -> (u32, u32) {
    let (mut w, mut h) = (width * scale, height * scale);
    let longest = w.max(h);
    if longest > max_pixels as f64 {
        let ratio = max_pixels as f64 / longest;
        (w, h) = (w * ratio, h * ratio);
    }
    if w * h > MAX_TOTAL_PIXELS {
        let ratio = (MAX_TOTAL_PIXELS / (w * h)).sqrt();
        (w, h) = (w * ratio, h * ratio);
    }
    ((w.round_ties_even() as u32).max(1), (h.round_ties_even() as u32).max(1))
}

pub use os::{emf_to_png, read_clipboard, sequence_number};

#[cfg(windows)]
mod os {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::thread::sleep;
    use std::time::Duration;

    use super::{encode_bgrx, failed, fit, Picture, Trouble, MAX_TOTAL_PIXELS};

    type Handle = *mut c_void;

    #[repr(C)]
    #[derive(Default, Clone, Copy)]
    struct Rect {
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct EmfHeader {
        kind: u32,
        size: u32,
        bounds: Rect,
        frame: Rect,
        /// 使わない残り(署名・版・色など。全部で 108 バイト)
        rest: [u32; 17],
    }

    #[repr(C)]
    #[derive(Default)]
    struct BitmapInfo {
        size: u32,
        width: i32,
        height: i32,
        planes: u16,
        bits: u16,
        compression: u32,
        image_size: u32,
        per_meter: [i32; 2],
        used: u32,
        important: u32,
        colors: [u32; 3],
    }

    #[repr(C)]
    struct Bitmap {
        kind: i32,
        width: i32,
        height: i32,
        stride: i32,
        planes: u16,
        bits_pixel: u16,
        bits: Handle,
    }

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(w: Handle) -> i32;
        fn CloseClipboard() -> i32;
        fn IsClipboardFormatAvailable(f: u32) -> i32;
        fn GetClipboardData(f: u32) -> Handle;
        fn GetClipboardSequenceNumber() -> u32;
        fn GetClipboardOwner() -> Handle;
        fn GetDC(w: Handle) -> Handle;
        fn ReleaseDC(w: Handle, dc: Handle) -> i32;
    }
    #[link(name = "gdi32")]
    extern "system" {
        fn CopyEnhMetaFileW(h: Handle, name: *const u16) -> Handle;
        fn SetEnhMetaFileBits(size: u32, data: *const u8) -> Handle;
        fn DeleteEnhMetaFile(h: Handle) -> i32;
        fn GetEnhMetaFileHeader(h: Handle, size: u32, head: *mut EmfHeader) -> u32;
        fn CreateCompatibleDC(dc: Handle) -> Handle;
        fn DeleteDC(dc: Handle) -> i32;
        fn CreateDIBSection(dc: Handle, info: *const BitmapInfo, usage: u32, bits: *mut Handle, section: Handle, offset: u32) -> Handle;
        fn SelectObject(dc: Handle, h: Handle) -> Handle;
        fn DeleteObject(h: Handle) -> i32;
        fn PatBlt(dc: Handle, x: i32, y: i32, w: i32, h: i32, rop: u32) -> i32;
        fn PlayEnhMetaFile(dc: Handle, h: Handle, r: *const Rect) -> i32;
        fn GdiFlush() -> i32;
        fn GetObjectW(h: Handle, size: i32, out: *mut Bitmap) -> i32;
        fn GetDIBits(dc: Handle, h: Handle, start: u32, lines: u32, bits: *mut u8, info: *mut BitmapInfo, usage: u32) -> i32;
    }

    const CF_BITMAP: u32 = 2;
    const CF_DIB: u32 = 8;
    const CF_EMF: u32 = 14;
    const WHITENESS: u32 = 0x00FF_0062;

    /// 32bit・上の行から
    fn info(width: u32, height: u32) -> BitmapInfo {
        BitmapInfo { size: 40, width: width as i32, height: -(height as i32), planes: 1, bits: 32, ..BitmapInfo::default() }
    }

    struct Clip;

    impl Clip {
        fn open() -> Result<Self, Trouble> {
            for _ in 0..30 {
                if unsafe { OpenClipboard(null_mut()) } != 0 {
                    return Ok(Self);
                }
                sleep(Duration::from_millis(100));
            }
            failed("クリップボードを開けませんでした（他のアプリが使用中の可能性があります）")
        }
    }

    impl Drop for Clip {
        fn drop(&mut self) {
            unsafe { CloseClipboard() };
        }
    }

    struct Emf(Handle);

    impl Drop for Emf {
        fn drop(&mut self) {
            unsafe { DeleteEnhMetaFile(self.0) };
        }
    }

    struct Screen(Handle);

    impl Screen {
        fn new() -> Self {
            Self(unsafe { GetDC(null_mut()) })
        }
    }

    impl Drop for Screen {
        fn drop(&mut self) {
            unsafe { ReleaseDC(null_mut(), self.0) };
        }
    }

    pub fn sequence_number() -> Option<u32> {
        Some(unsafe { GetClipboardSequenceNumber() })
    }

    /// 拡張メタファイルのバイト列(Word の1ページ目)を PNG にする
    pub fn emf_to_png(data: &[u8], scale: f64, max_pixels: u32) -> Result<Picture, Trouble> {
        if data.is_empty() {
            return failed("拡張メタファイルが空です");
        }
        let h = unsafe { SetEnhMetaFileBits(data.len() as u32, data.as_ptr()) };
        if h.is_null() {
            return failed("拡張メタファイルを読めませんでした");
        }
        draw(Emf(h), scale, max_pixels)
    }

    fn draw(emf: Emf, scale: f64, max_pixels: u32) -> Result<Picture, Trouble> {
        let mut head = EmfHeader::default();
        unsafe { GetEnhMetaFileHeader(emf.0, size_of::<EmfHeader>() as u32, &mut head) };
        // frame は 0.01mm 単位
        let (w, h) = ((head.frame.right - head.frame.left) as f64, (head.frame.bottom - head.frame.top) as f64);
        let (w, h) = if w > 0.0 && h > 0.0 {
            (w * 96.0 / 2540.0, h * 96.0 / 2540.0)
        } else {
            ((head.bounds.right - head.bounds.left + 1) as f64, (head.bounds.bottom - head.bounds.top + 1) as f64)
        };
        if w <= 0.0 || h <= 0.0 {
            return failed("画像サイズを判定できませんでした");
        }
        let (width, height) = fit(w, h, scale, max_pixels);
        let pixels = render(&emf, width, height)?;
        Ok(Picture { png: encode_bgrx(width, height, &pixels), format: "emf", width, height })
    }

    fn render(emf: &Emf, width: u32, height: u32) -> Result<Vec<u8>, Trouble> {
        let screen = Screen::new();
        unsafe {
            let dc = CreateCompatibleDC(screen.0);
            let mut bits: Handle = null_mut();
            let bitmap = CreateDIBSection(screen.0, &info(width, height), 0, &mut bits, null_mut(), 0);
            if bitmap.is_null() || bits.is_null() {
                DeleteDC(dc);
                return failed("描画用のメモリを確保できませんでした");
            }
            let old = SelectObject(dc, bitmap);
            PatBlt(dc, 0, 0, width as i32, height as i32, WHITENESS);
            PlayEnhMetaFile(dc, emf.0, &Rect { left: 0, top: 0, right: width as i32, bottom: height as i32 });
            GdiFlush();
            let pixels = std::slice::from_raw_parts(bits as *const u8, width as usize * height as usize * 4).to_vec();
            SelectObject(dc, old);
            DeleteObject(bitmap);
            DeleteDC(dc);
            Ok(pixels)
        }
    }

    fn read_emf(scale: f64, max_pixels: u32) -> Result<Picture, Trouble> {
        let emf = {
            let _open = Clip::open()?;
            let h = unsafe { GetClipboardData(CF_EMF) };
            if h.is_null() {
                return failed("拡張メタファイルを取得できませんでした");
            }
            // クリップボードのものは持ち主が別なので、写して使う
            let mine = unsafe { CopyEnhMetaFileW(h, null()) };
            if mine.is_null() {
                return failed("拡張メタファイルを複製できませんでした");
            }
            Emf(mine)
        };
        draw(emf, scale, max_pixels)
    }

    fn read_bitmap() -> Result<Picture, Trouble> {
        let _open = Clip::open()?;
        let h = unsafe { GetClipboardData(CF_BITMAP) };
        if h.is_null() {
            return failed("ビットマップを取得できませんでした");
        }
        let mut bm = Bitmap { kind: 0, width: 0, height: 0, stride: 0, planes: 0, bits_pixel: 0, bits: null_mut() };
        if unsafe { GetObjectW(h, size_of::<Bitmap>() as i32, &mut bm) } == 0 {
            return failed("ビットマップ情報を取得できませんでした");
        }
        let (width, height) = (bm.width, bm.height.saturating_abs());
        if width <= 0 || height <= 0 || width as f64 * height as f64 > MAX_TOTAL_PIXELS {
            return failed(format!("ビットマップのサイズが不正です（{width}×{height}）"));
        }
        let (width, height) = (width as u32, height as u32);
        let mut pixels = vec![0u8; width as usize * height as usize * 4];
        let screen = Screen::new();
        let lines = unsafe { GetDIBits(screen.0, h, 0, height, pixels.as_mut_ptr(), &mut info(width, height), 0) };
        if lines != height as i32 {
            return failed("ビットマップの画素を読み取れませんでした");
        }
        Ok(Picture { png: encode_bgrx(width, height, &pixels), format: "bitmap", width, height })
    }

    /// クリップボードの絵。`before` と同じ番号のあいだは「まだコピーされていない」とみなし、
    /// `owner`(こちらの Excel・Word)が置いたものかも確かめる
    pub fn read_clipboard(scale: f64, max_pixels: u32, before: Option<u32>, owner: Option<u32>) -> Result<Picture, Trouble> {
        let mut last = Trouble::Failed("クリップボードから画像を取得できませんでした".into());
        for _ in 0..15 {
            let done = if before.is_some() && sequence_number() == before {
                failed("クリップボードが更新されていません（コピー失敗の可能性）")
            } else {
                if let (Some(want), Some(pid)) = (owner, super::super::proc::pid_from_hwnd(unsafe { GetClipboardOwner() } as i64)) {
                    if pid != want {
                        return Err(Trouble::Taken(format!("ほかのアプリがクリップボードを使いました(pid={pid})")));
                    }
                }
                let has = |f: u32| unsafe { IsClipboardFormatAvailable(f) } != 0;
                if has(CF_EMF) {
                    read_emf(scale, max_pixels)
                } else if has(CF_BITMAP) || has(CF_DIB) {
                    read_bitmap()
                } else {
                    failed("クリップボードに画像データがありません")
                }
            };
            match done {
                Ok(p) => return Ok(p),
                Err(e) => last = e,
            }
            sleep(Duration::from_millis(200));
        }
        Err(last)
    }
}

#[cfg(not(windows))]
mod os {
    use super::{failed, Picture, Trouble};

    pub fn sequence_number() -> Option<u32> {
        None
    }

    pub fn emf_to_png(_: &[u8], _: f64, _: u32) -> Result<Picture, Trouble> {
        failed("拡張メタファイルの描画は Windows でのみ使用できます")
    }

    pub fn read_clipboard(_: f64, _: u32, _: Option<u32>, _: Option<u32>) -> Result<Picture, Trouble> {
        failed("クリップボードからの画像取得は Windows でのみ使用できます")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 右は Python の `_fit` の答え
    #[test]
    fn 描く大きさ() {
        assert_eq!(fit(793.7, 1122.5, 2.0, 3200), (1587, 2245));
        assert_eq!(fit(793.7, 1122.5, 4.0, 3200), (2263, 3200));
        assert_eq!(fit(1000.0, 1000.0, 10.0, 10000), (6325, 6325));
        assert_eq!(fit(0.1, 2.5, 1.0, 400), (1, 2));
    }

    #[test]
    fn pngの形() {
        let png = encode_bgrx(2, 1, &[1, 2, 3, 0, 4, 5, 6, 0]);
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[16..24], [0, 0, 0, 2, 0, 0, 0, 1]);
        let at = png.windows(4).position(|w| w == b"IDAT").unwrap();
        let mut raw = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(&png[at + 4..]), &mut raw).unwrap();
        assert_eq!(raw, [0, 3, 2, 1, 6, 5, 4]);
    }
}
