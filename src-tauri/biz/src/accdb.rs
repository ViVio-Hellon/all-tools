//! 土6 Access(.accdb / .mdb)のファイルを、ACE を使わずに直接読む(看板・日報の `accdb/reader.py` `types.py`)。
//!
//! 読むだけで、書かない。パスワード付きのファイルと、リンクした表は読めない。
//! 壊れたファイルでも Python と同じ所で断るように、範囲の外の読み方(負の位置は末尾から)も Python に合わせてある。

use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;
use std::rc::Rc;

use chrono::{NaiveDate, NaiveDateTime, TimeDelta};

use crate::pynum::Value;

const PAGE_DATA: u8 = 1;
const PAGE_TABLE_DEF: u8 = 2;
const PAGE_USAGE_BITMAP: u8 = 5;

/// 行の位置の上のビット: 0x4000 だけ = 別のページへ移った行の元 / 0x8000 だけ = 移った先(本物) / 両方 = 消した行
const ROW_DELETED: u16 = 0x8000;
const ROW_OVERFLOW: u16 = 0x4000;
const ROW_OFFSET_MASK: u16 = 0x1fff;

// 列の型
pub const BOOL: u8 = 0x01;
pub const BYTE: u8 = 0x02;
pub const INT: u8 = 0x03;
pub const LONG: u8 = 0x04;
pub const MONEY: u8 = 0x05;
pub const FLOAT: u8 = 0x06;
pub const DOUBLE: u8 = 0x07;
pub const DATETIME: u8 = 0x08;
pub const BINARY: u8 = 0x09;
pub const TEXT: u8 = 0x0a;
pub const OLE: u8 = 0x0b;
pub const MEMO: u8 = 0x0c;
pub const REPID: u8 = 0x0f;
pub const NUMERIC: u8 = 0x10;
pub const COMPLEX: u8 = 0x12;

/// 読めなかったわけ
#[derive(Debug)]
pub enum Broken {
    /// ファイルを開けない(共有が切れた・掴まれている・無い)
    Os(std::io::Error),
    /// 形が違う・表が無い(`AccdbError`)
    Shape(String),
    /// 中身が途切れている(Python では `struct.error` と `IndexError`)
    Cut(String),
}

impl std::fmt::Display for Broken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Os(e) => write!(f, "{e}"),
            Self::Shape(t) | Self::Cut(t) => f.write_str(t),
        }
    }
}

impl std::error::Error for Broken {}

pub type Read<T> = Result<T, Broken>;

/// 1つの欄の値
#[derive(Debug, Clone, PartialEq)]
pub enum Cell {
    Null,
    Bool(bool),
    Int(i64),
    /// i64 に入らない十進型の整数
    Big(String),
    Float(f64),
    Text(String),
    Bytes(Vec<u8>),
    Date(NaiveDateTime),
}

impl Cell {
    /// SQLite へ入れる形(`to_sqlite_value`)。日時は `yyyy/mm/dd hh:nn:ss`。大きすぎる整数は入らない
    pub fn to_sqlite(&self) -> Option<Value> {
        Some(match self {
            Self::Null => Value::Null,
            Self::Bool(b) => Value::Bool(*b),
            Self::Int(i) => Value::Int(*i),
            Self::Big(_) => return None,
            Self::Float(v) => Value::Float(*v),
            Self::Text(t) => Value::Text(t.clone()),
            Self::Bytes(b) => Value::Blob(b.clone()),
            Self::Date(d) => Value::Text(d.format("%Y/%m/%d %H:%M:%S").to_string()),
        })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Column {
    pub name: String,
    pub index: u16,
    pub access_type: u8,
    pub length: u16,
    pub is_variable: bool,
    pub is_auto_number: bool,
    /// 十進型の小数点の位置
    pub scale: u8,
    var_index: u16,
    fixed_offset: u16,
}

impl Column {
    /// 数・日付・文字の3つに分ける(VBA `AdoTypeToCategory`)
    pub fn category(&self) -> &'static str {
        match self.access_type {
            BOOL | BYTE | INT | LONG | MONEY | FLOAT | DOUBLE | NUMERIC | COMPLEX => "NUMBER",
            DATETIME => "DATE",
            _ => "TEXT",
        }
    }

    /// SQLite の列の型
    pub fn sqlite_type(&self) -> &'static str {
        match self.access_type {
            BYTE | INT | LONG | BOOL | COMPLEX => "INTEGER",
            FLOAT | DOUBLE | MONEY | NUMERIC => "REAL",
            BINARY | OLE => "BLOB",
            _ => "TEXT",
        }
    }
}

struct TableDef {
    page: usize,
    num_rows: u32,
    columns: Vec<Column>,
    owned_pages_ref: u32,
}

/// Jet3(Access 97)と、Jet4・ACE の違い
struct Format {
    page_size: usize,
    jet4: bool,
    num_rows: i64,
    num_cols: i64,
    num_indexes: i64,
    owned_pages: i64,
    index_block: usize,
    index_definition: usize,
    column_header: usize,
    col_number: i64,
    col_var_index: i64,
    col_flags: usize,
    col_fixed_offset: i64,
    col_length: i64,
    data_num_rows: i64,
}

const JET4: Format = Format {
    page_size: 4096, jet4: true, num_rows: 16, num_cols: 45, num_indexes: 51, owned_pages: 55, index_block: 63, index_definition: 12,
    column_header: 25, col_number: 5, col_var_index: 7, col_flags: 15, col_fixed_offset: 21, col_length: 23, data_num_rows: 12,
};
const JET3: Format = Format {
    page_size: 2048, jet4: false, num_rows: 12, num_cols: 25, num_indexes: 31, owned_pages: 35, index_block: 43, index_definition: 8,
    column_header: 18, col_number: 1, col_var_index: 3, col_flags: 13, col_fixed_offset: 14, col_length: 16, data_num_rows: 8,
};

// ---- Python の読み方(`buf[i]`・`struct.unpack_from`・`buf[a:b]`)

fn cut<T>(text: impl Into<String>) -> Read<T> {
    Err(Broken::Cut(text.into()))
}

fn byte(buf: &[u8], at: i64) -> Read<u8> {
    let i = if at < 0 { at + buf.len() as i64 } else { at };
    usize::try_from(i).ok().and_then(|i| buf.get(i)).copied().map_or_else(|| cut("index out of range"), Ok)
}

fn unpack<const N: usize>(buf: &[u8], at: i64) -> Read<[u8; N]> {
    let len = buf.len() as i64;
    let mut i = at;
    if at < 0 {
        if at + N as i64 > 0 {
            return cut(format!("not enough data to unpack {N} bytes at offset {at}"));
        }
        if at + len < 0 {
            return cut(format!("offset {at} out of range for {len}-byte buffer"));
        }
        i += len;
    }
    match buf.get(i as usize..i as usize + N) {
        Some(b) => Ok(b.try_into().unwrap()),
        None => cut(format!("unpack_from requires a buffer of at least {} bytes for unpacking {N} bytes at offset {i} (actual buffer size is {len})", i + N as i64)),
    }
}

fn u16_at(buf: &[u8], at: i64) -> Read<u16> {
    unpack(buf, at).map(u16::from_le_bytes)
}

fn u32_at(buf: &[u8], at: i64) -> Read<u32> {
    unpack(buf, at).map(u32::from_le_bytes)
}

fn slice(buf: &[u8], from: i64, to: i64) -> &[u8] {
    let len = buf.len() as i64;
    let at = |i: i64| (if i < 0 { i + len } else { i }).clamp(0, len) as usize;
    let (a, b) = (at(from), at(to));
    if a < b { &buf[a..b] } else { &[] }
}

/// 表の名前と、定義のページ
type Catalog = Rc<Vec<(String, usize)>>;

pub struct Accdb {
    path: String,
    data: Vec<u8>,
    fmt: &'static Format,
    page_count: usize,
    catalog: RefCell<Option<Catalog>>,
    defs: RefCell<Vec<Rc<TableDef>>>,
}

impl Accdb {
    pub fn open(path: &Path) -> Read<Self> {
        Self::from_bytes(&path.display().to_string(), std::fs::read(path).map_err(Broken::Os)?)
    }

    pub fn from_bytes(path: &str, data: Vec<u8>) -> Read<Self> {
        if data.len() < 0x20 {
            return Err(Broken::Shape(format!("ファイルが小さすぎます: {path}")));
        }
        let signature = &data[4..19];
        if signature != b"Standard Jet DB" && signature != b"Standard ACE DB" {
            return Err(Broken::Shape(format!("Access ファイルとして認識できません(signature={}): {path}", bytes_repr(signature))));
        }
        let fmt = if data[0x14] == 0 { &JET3 } else { &JET4 };
        Ok(Self { path: path.into(), page_count: data.len() / fmt.page_size, data, fmt, catalog: RefCell::default(), defs: RefCell::default() })
    }

    pub fn path(&self) -> &str {
        &self.path
    }

    fn page(&self, number: usize) -> Read<&[u8]> {
        if number >= self.page_count {
            return Err(Broken::Shape(format!("ページ番号が範囲外です: {number}")));
        }
        Ok(&self.data[number * self.fmt.page_size..(number + 1) * self.fmt.page_size])
    }

    // ---- 表の一覧

    /// 表の名前(名前の順)。ふつうは Access の内部の表を除く
    pub fn table_names(&self, include_system: bool) -> Read<Vec<String>> {
        let mut names: Vec<String> = self.catalog()?.iter().map(|(n, _)| n.clone()).collect();
        names.sort();
        names.retain(|n| include_system || !(n.starts_with("MSys") || n.starts_with('~')));
        Ok(names)
    }

    fn catalog(&self) -> Read<Catalog> {
        if let Some(c) = &*self.catalog.borrow() {
            return Ok(c.clone());
        }
        // MSysObjects の定義は、いつも2ページ目
        let def = self.table_def(2)?;
        let place = |name: &str| def.columns.iter().rposition(|c| c.name == name);
        let (kind, name, id) = (place("Type"), place("Name"), place("Id"));
        let mut found: Vec<(String, usize)> = Vec::new();
        for row in self.rows(&def)? {
            let get = |at: Option<usize>| at.map_or(&Cell::Null, |i| &row[i]);
            if !matches!(get(kind), Cell::Int(1) | Cell::Bool(true)) && *get(kind) != Cell::Float(1.0) {
                continue;
            }
            let (Cell::Text(name), id) = (get(name), get(id)) else { continue };
            let id = match id {
                Cell::Int(i) => (i & 0x00ff_ffff) as usize,
                Cell::Bool(b) => usize::from(*b),
                _ => continue,
            };
            match found.iter_mut().find(|(n, _)| n == name) {
                Some(one) => one.1 = id,
                None => found.push((name.clone(), id)),
            }
        }
        let found = Rc::new(found);
        *self.catalog.borrow_mut() = Some(found.clone());
        Ok(found)
    }

    pub fn has_table(&self, name: &str) -> Read<bool> {
        Ok(self.catalog()?.iter().any(|(n, _)| n == name))
    }

    fn def_of(&self, name: &str) -> Read<Rc<TableDef>> {
        let page = self.catalog()?.iter().find(|(n, _)| n == name).map(|(_, p)| *p);
        self.table_def(page.ok_or_else(|| Broken::Shape(format!("テーブルが見つかりません: {name}")))?)
    }

    pub fn columns(&self, name: &str) -> Read<Vec<Column>> {
        Ok(self.def_of(name)?.columns.clone())
    }

    /// 表の定義に書いてある行数(読めた行数と突き合わせる)
    pub fn defined_rows(&self, name: &str) -> Read<u32> {
        Ok(self.def_of(name)?.num_rows)
    }

    /// 1つの表の全部の行。値の並びは列の並びと同じ
    pub fn read_table(&self, name: &str) -> Read<(Vec<Column>, Vec<Vec<Cell>>)> {
        let def = self.def_of(name)?;
        Ok((def.columns.clone(), self.rows(&def)?))
    }

    // ---- 表の定義

    fn table_def(&self, number: usize) -> Read<Rc<TableDef>> {
        if let Some(d) = self.defs.borrow().iter().find(|d| d.page == number) {
            return Ok(d.clone());
        }
        let fmt = self.fmt;
        let mut data = self.page(number)?.to_vec();
        if data[0] != PAGE_TABLE_DEF {
            return Err(Broken::Shape(format!("テーブル定義ページではありません(page={number}, type={:#x})", data[0])));
        }
        // 続きのページをつなぐ(頭の8バイトを除く)
        let mut next = u32_at(&data, 4)? as usize;
        let mut visited = HashSet::from([number]);
        while next != 0 && next < self.page_count && visited.insert(next) {
            let more = self.page(next)?;
            data.extend_from_slice(&more[8..]);
            next = u32_at(more, 4)? as usize;
        }
        let num_cols = u16_at(&data, fmt.num_cols)? as usize;
        let indexes = u32_at(&data, fmt.num_indexes)? as usize;
        let mut at = fmt.index_block + indexes * fmt.index_definition;
        let mut columns = Vec::with_capacity(num_cols);
        for _ in 0..num_cols {
            let e = slice(&data, at as i64, (at + fmt.column_header) as i64);
            if e.len() < fmt.column_header {
                let name = if number == 2 { "MSysObjects".to_string() } else { self.name_of(number) };
                return Err(Broken::Shape(format!("列定義が途切れています: {name}")));
            }
            let flags = e[fmt.col_flags];
            columns.push(Column {
                name: String::new(), index: u16_at(e, fmt.col_number)?, access_type: e[0], length: u16_at(e, fmt.col_length)?,
                is_variable: flags & 1 == 0, is_auto_number: flags & 4 != 0, scale: if fmt.jet4 { e[12] } else { 0 },
                var_index: u16_at(e, fmt.col_var_index)?, fixed_offset: u16_at(e, fmt.col_fixed_offset)?,
            });
            at += fmt.column_header;
        }
        for c in &mut columns {
            let len = if fmt.jet4 { u16_at(&data, at as i64)? as usize } else { byte(&data, at as i64)? as usize };
            at += if fmt.jet4 { 2 } else { 1 };
            let raw = slice(&data, at as i64, (at + len) as i64);
            at += len;
            c.name = if fmt.jet4 { decode_text(raw) } else { cp1252(raw) };
        }
        columns.sort_by_key(|c| c.index);
        let def = Rc::new(TableDef { page: number, num_rows: u32_at(&data, fmt.num_rows)?, columns, owned_pages_ref: u32_at(&data, fmt.owned_pages)? });
        self.defs.borrow_mut().push(def.clone());
        Ok(def)
    }

    fn name_of(&self, page: usize) -> String {
        self.catalog.borrow().iter().flat_map(|c| c.iter()).find(|(_, p)| *p == page).map(|(n, _)| n.clone()).unwrap_or_default()
    }

    // ---- 行

    /// その表のデータのページ。持ち主の欄だけを見ると、解放した古いページも拾うので、使用状況の表をたどる
    fn owned_pages(&self, def: &TableDef) -> Read<Vec<usize>> {
        let reference = def.owned_pages_ref;
        let pages = self.usage_map((reference >> 8) as usize, i64::from(reference & 0xff))?;
        Ok(pages.into_iter().filter(|p| *p < self.page_count && self.data[p * self.fmt.page_size] == PAGE_DATA).collect())
    }

    fn usage_map(&self, page: usize, row: i64) -> Read<Vec<usize>> {
        if page >= self.page_count {
            return Ok(vec![]);
        }
        let row = match self.row_bytes(self.page(page)?, row)? {
            Some(r) if r.len() >= 5 => r,
            _ => return Ok(vec![]),
        };
        match row[0] {
            0 => Ok(bitmap_pages(&row[5..], u32_at(row, 1)? as usize)),
            1 => self.reference_map(row),
            _ => Ok(vec![]),
        }
    }

    /// ページの番号が並ぶ形。並びの始まりは1と5のどちらもあるので、使用状況のページを多く指すほうを使う
    fn reference_map(&self, row: &[u8]) -> Read<Vec<usize>> {
        let span = (self.fmt.page_size - 4) * 8;
        let collect = |base: usize| -> Read<Vec<(usize, usize)>> {
            let mut found = Vec::new();
            for (slot, at) in (base..row.len().saturating_sub(3)).step_by(4).enumerate() {
                let page = u32_at(row, at as i64)? as usize;
                if page != 0 && page < self.page_count && self.page(page)?[0] == PAGE_USAGE_BITMAP {
                    found.push((slot * span, page));
                }
            }
            Ok(found)
        };
        let (one, five) = (collect(1)?, collect(5)?);
        let mut pages = Vec::new();
        for (base, page) in if five.len() > one.len() { five } else { one } {
            pages.extend(bitmap_pages(&self.page(page)?[4..], base));
        }
        Ok(pages)
    }

    fn row_bytes<'a>(&self, page: &'a [u8], row: i64) -> Read<Option<&'a [u8]>> {
        let at = self.fmt.data_num_rows;
        if row >= i64::from(u16_at(page, at)?) {
            return Ok(None);
        }
        let raw = u16_at(page, at + 2 + row * 2)?;
        if raw & (ROW_DELETED | ROW_OVERFLOW) != 0 {
            return Ok(None);
        }
        let (start, end) = (i64::from(raw & ROW_OFFSET_MASK), self.row_end(page, row)?);
        Ok((end > start).then(|| slice(page, start, end)))
    }

    fn row_end(&self, page: &[u8], row: i64) -> Read<i64> {
        if row == 0 {
            return Ok(self.fmt.page_size as i64);
        }
        Ok(i64::from(u16_at(page, self.fmt.data_num_rows + 2 + (row - 1) * 2)? & ROW_OFFSET_MASK))
    }

    fn rows(&self, def: &TableDef) -> Read<Vec<Vec<Cell>>> {
        let mut out = Vec::new();
        for number in self.owned_pages(def)? {
            let page = self.page(number)?;
            if u32_at(page, 4)? as usize != def.page {
                continue;
            }
            for i in 0..i64::from(u16_at(page, self.fmt.data_num_rows)?) {
                let raw = u16_at(page, self.fmt.data_num_rows + 2 + i * 2)?;
                // 消した行か、移った行の元。移った先を、そのページで読む
                if raw & ROW_OVERFLOW != 0 {
                    continue;
                }
                let (start, end) = (i64::from(raw & ROW_OFFSET_MASK), self.row_end(page, i)?);
                if end > start {
                    out.extend(self.parse_row(def, page, start, end - 1));
                }
            }
        }
        Ok(out)
    }

    /// 1行。並び: [列数][固定長][可変長][可変長の位置の表][可変長の列数][空の印]。形が壊れていれば None
    fn parse_row(&self, def: &TableDef, page: &[u8], start: i64, end: i64) -> Option<Vec<Cell>> {
        let (num_cols, data_start) = if self.fmt.jet4 { (i64::from(u16_at(page, start).ok()?), start + 2) } else { (i64::from(byte(page, start).ok()?), start + 1) };
        let mask_size = (num_cols + 7) / 8;
        let mask_start = end - mask_size + 1;
        let mask = slice(page, mask_start, mask_start + mask_size);
        let offsets: Vec<i64> = if self.fmt.jet4 {
            let n = i64::from(u16_at(page, end - mask_size - 1).ok()?);
            (0..=n).map(|i| u16_at(page, end - mask_size - 3 - i * 2).map(i64::from)).collect::<Read<_>>().ok()?
        } else {
            let n = i64::from(byte(page, end - mask_size).ok()?);
            (0..=n).map(|i| byte(page, end - mask_size - 1 - i).map(i64::from)).collect::<Read<_>>().ok()?
        };
        Some(def.columns.iter().map(|c| {
            let at = c.index as usize;
            let filled = (at as i64) < num_cols * 8 && mask.get(at / 8).is_some_and(|b| b & (1 << (at % 8)) != 0);
            if c.access_type == BOOL {
                return Cell::Bool(filled);
            }
            if !filled {
                return Cell::Null;
            }
            if c.is_variable {
                let i = c.var_index as usize;
                let (Some(a), Some(b)) = (offsets.get(i), offsets.get(i + 1)) else { return Cell::Null };
                let (a, b) = (start + a.min(b), start + a.max(b));
                return self.variable(c.access_type, slice(page, a, b)).unwrap_or(Cell::Null);
            }
            let from = data_start + i64::from(c.fixed_offset);
            convert_fixed(c.access_type, c.scale, slice(page, from, from + fixed_size(c.access_type).unwrap_or(i64::from(c.length)))).unwrap_or(Cell::Null)
        }).collect())
    }

    fn variable(&self, kind: u8, raw: &[u8]) -> Read<Cell> {
        Ok(match kind {
            TEXT => Cell::Text(decode_text(raw)),
            MEMO => Cell::Text(decode_text(&self.long_value(raw)?)),
            OLE => Cell::Bytes(self.long_value(raw)?),
            _ => Cell::Bytes(raw.to_vec()),
        })
    }

    /// メモと OLE の本体(別のページに置いてある)
    fn long_value(&self, raw: &[u8]) -> Read<Vec<u8>> {
        if raw.len() < 12 {
            return Ok(raw.to_vec());
        }
        let head = u32_at(raw, 0)?;
        let (length, flags) = ((head & 0x00ff_ffff) as usize, head >> 24);
        if flags & 0x80 != 0 {
            return Ok(slice(raw, 12, 12 + length as i64).to_vec());
        }
        let chained = flags & 0x40 == 0;
        let mut pointer = u32_at(raw, 4)?;
        let (mut out, mut seen) = (Vec::new(), HashSet::new());
        while pointer >> 8 != 0 && out.len() < length {
            let (number, row) = ((pointer >> 8) as usize, i64::from(pointer & 0xff));
            if number >= self.page_count || !seen.insert(pointer) {
                break;
            }
            let page = self.page(number)?;
            if page[0] != PAGE_DATA || row >= i64::from(u16_at(page, self.fmt.data_num_rows)?) {
                break;
            }
            let start = u16_at(page, self.fmt.data_num_rows + 2 + row * 2)? & ROW_OFFSET_MASK;
            let chunk = slice(page, i64::from(start), self.row_end(page, row)?);
            if !chained {
                out.extend_from_slice(chunk);
                break;
            }
            if chunk.len() < 4 {
                break;
            }
            pointer = u32_at(chunk, 0)?;
            out.extend_from_slice(&chunk[4..]);
        }
        out.truncate(length);
        Ok(out)
    }
}

fn fixed_size(kind: u8) -> Option<i64> {
    Some(match kind {
        BOOL => 0,
        BYTE => 1,
        INT => 2,
        LONG | FLOAT | COMPLEX => 4,
        MONEY | DOUBLE | DATETIME => 8,
        REPID => 16,
        NUMERIC => 17,
        _ => return None,
    })
}

fn bitmap_pages(bitmap: &[u8], base: usize) -> Vec<usize> {
    bitmap.iter().enumerate().flat_map(|(i, b)| (0..8).filter(move |bit| b & (1 << bit) != 0).map(move |bit| base + i * 8 + bit)).collect()
}

/// Access の文字。頭が FF FE なら、1バイト1文字の区間と UTF-16 の区間が 00 で入れ替わる
pub fn decode_text(raw: &[u8]) -> String {
    let wide = |b: &[u8]| -> String {
        char::decode_utf16(b.chunks_exact(2).map(|p| u16::from_le_bytes([p[0], p[1]]))).map(|c| c.unwrap_or('\u{fffd}')).collect()
    };
    let Some(buf) = raw.strip_prefix(&[0xff, 0xfe]) else { return wide(raw) };
    let (mut out, mut at, mut narrow) = (String::new(), 0, true);
    while at < buf.len() {
        if buf[at] == 0 {
            narrow = !narrow;
            at += 1;
        } else if narrow {
            out.push(buf[at] as char);
            at += 1;
        } else if at + 1 < buf.len() {
            out += &wide(&buf[at..at + 2]);
            at += 2;
        } else {
            break;
        }
    }
    out
}

fn cp1252(raw: &[u8]) -> String {
    // encoding_rs(ブラウザーの決まり)は、割り当ての無い5つを通すので、Python と同じ「読めない」にする
    raw.iter().map(|b| match b {
        0x81 | 0x8d | 0x8f | 0x90 | 0x9d => '\u{fffd}',
        b => encoding_rs::WINDOWS_1252.decode_without_bom_handling(&[*b]).0.chars().next().unwrap(),
    }).collect()
}

pub fn convert_fixed(kind: u8, scale: u8, raw: &[u8]) -> Read<Cell> {
    Ok(match kind {
        BYTE => Cell::Int(byte(raw, 0)?.into()),
        INT => Cell::Int(i16::from_le_bytes(unpack(raw, 0)?).into()),
        LONG | COMPLEX => Cell::Int(i32::from_le_bytes(unpack(raw, 0)?).into()),
        FLOAT => Cell::Float(single(f32::from_le_bytes(unpack(raw, 0)?))?),
        DOUBLE => Cell::Float(f64::from_le_bytes(unpack(raw, 0)?)),
        MONEY => Cell::Float(i64::from_le_bytes(unpack(raw, 0)?) as f64 / 10000.0),
        DATETIME => serial_to_datetime(f64::from_le_bytes(unpack(raw, 0)?)).map_or(Cell::Null, Cell::Date),
        REPID => Cell::Text(guid(raw)?),
        NUMERIC => decimal(raw, scale),
        _ => Cell::Bytes(raw.to_vec()),
    })
}

/// 単精度を、Access が見せるのと同じ数にする(同じ4バイトに戻る、いちばん短い書き方)
fn single(value: f32) -> Read<f64> {
    let wide = f64::from(value);
    if !value.is_finite() {
        return Ok(wide);
    }
    for digits in 0..9 {
        let near: f64 = format!("{wide:.digits$e}").parse().unwrap();
        // 単精度に入らない大きさは、Python では断られる
        if (near as f32).is_infinite() {
            return cut("float too large to pack with f format");
        }
        if near as f32 == value {
            return Ok(near);
        }
    }
    Ok(wide)
}

/// 十進型。符号1バイト + 4バイトの整数4つ(大きい桁から)。小数点の位置は列の定義にある
fn decimal(raw: &[u8], scale: u8) -> Cell {
    if raw.len() < 17 {
        return Cell::Null;
    }
    let word = |i: usize| u128::from(u32::from_le_bytes(raw[1 + i * 4..5 + i * 4].try_into().unwrap()));
    let number = word(0) << 96 | word(1) << 64 | word(2) << 32 | word(3);
    // Python の十進数は28桁までに丸める(ちょうど半分は偶数の側へ)
    let (mut kept, mut zeros) = (number, 0);
    let over = number.to_string().len().saturating_sub(28) as u32;
    if over > 0 {
        let unit = 10u128.pow(over);
        let (q, r) = (number / unit, number % unit);
        kept = q + u128::from(r > unit / 2 || (r == unit / 2 && q % 2 == 1));
        zeros = over;
    }
    let sign = if raw[0] != 0 && number != 0 { "-" } else { "" };
    if scale > 0 {
        return Cell::Float(format!("{sign}{kept}e{}", i64::from(zeros) - i64::from(scale)).parse().unwrap());
    }
    let text = format!("{sign}{kept}{}", "0".repeat(zeros as usize));
    text.parse().map_or(Cell::Big(text), Cell::Int)
}

fn guid(raw: &[u8]) -> Read<String> {
    if raw.len() < 16 {
        return Ok(String::new());
    }
    let tail: String = raw[8..16].iter().map(|b| format!("{b:02X}")).collect();
    Ok(format!("{{{:08X}-{:04X}-{:04X}-{}-{}}}", u32_at(raw, 0)?, u16_at(raw, 4)?, u16_at(raw, 6)?, &tail[..4], &tail[4..]))
}

/// Access の日付の数(1899/12/30 から何日か)。Python の `timedelta(days=数)` と同じ丸め方
pub fn serial_to_datetime(serial: f64) -> Option<NaiveDateTime> {
    const DAY: f64 = 86_400_000_000.0;
    if !serial.is_finite() || serial.abs() >= 1e9 {
        return None;
    }
    let (days, part) = (serial.trunc(), DAY * serial.fract());
    let (whole, left) = (days as i64 * DAY as i64 + part.trunc() as i64, part.fract());
    let mut more = left.round();
    if (more - left).abs() == 0.5 {
        let odd = (whole & 1) as f64;
        more = 2.0 * ((left + odd) * 0.5).round() - odd;
    }
    let date = NaiveDate::from_ymd_opt(1899, 12, 30)?.and_hms_opt(0, 0, 0)?.checked_add_signed(TimeDelta::microseconds(whole + more as i64))?;
    let year = chrono::Datelike::year(&date);
    (1..=9999).contains(&year).then_some(date)
}

fn bytes_repr(raw: &[u8]) -> String {
    let quote = if raw.contains(&b'\'') && !raw.contains(&b'"') { '"' } else { '\'' };
    let inner: String = raw.iter().map(|b| match b {
        b'\n' => "\\n".into(),
        b'\r' => "\\r".into(),
        b'\t' => "\\t".into(),
        b'\\' => "\\\\".into(),
        b if *b as char == quote => format!("\\{quote}"),
        0x20..=0x7e => (*b as char).to_string(),
        b => format!("\\x{b:02x}"),
    }).collect();
    format!("b{quote}{inner}{quote}")
}
