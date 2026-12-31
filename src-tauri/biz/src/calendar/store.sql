
PRAGMA foreign_keys = ON;

-- 休み・連絡の本体 (Access: 休み管理)
CREATE TABLE IF NOT EXISTS "休み管理" (
    "ID"        INTEGER PRIMARY KEY AUTOINCREMENT,
    "access_id" INTEGER,          -- Access 側の ID (Python で新規作成した行は NULL)
    "日付"       TEXT NOT NULL,     -- yyyy/mm/dd
    "区分"       TEXT NOT NULL,
    "登録内容"    TEXT NOT NULL DEFAULT '',
    "識別コード"  TEXT NOT NULL DEFAULT '',
    "直"        TEXT NOT NULL DEFAULT '',
    "残業者"     TEXT NOT NULL DEFAULT '',
    "早出者"     TEXT NOT NULL DEFAULT '',
    "班"        TEXT NOT NULL DEFAULT '',
    "ライン"     TEXT NOT NULL DEFAULT '',
    -- ここから下は後から足した列 (VER4.2.4)。古い DB には _upgrade_data_columns が足す
    "記入班"     TEXT NOT NULL DEFAULT '',   -- 連絡を残した班
    "登録日時"   TEXT NOT NULL DEFAULT ''    -- 保存した時刻
);
CREATE INDEX IF NOT EXISTS "idx_data_date" ON "休み管理" ("日付");
CREATE INDEX IF NOT EXISTS "idx_data_access_id" ON "休み管理" ("access_id");

-- 削除履歴 (Access: 削除履歴)
CREATE TABLE IF NOT EXISTS "削除履歴" (
    "ID"        INTEGER PRIMARY KEY AUTOINCREMENT,
    "access_id" INTEGER,
    "削除日時"    TEXT NOT NULL,
    "削除実行者"  TEXT NOT NULL DEFAULT '',
    "対象日付"    TEXT NOT NULL,
    "区分"       TEXT NOT NULL DEFAULT '',
    "登録内容"    TEXT NOT NULL DEFAULT '',
    "識別コード"  TEXT NOT NULL DEFAULT '',
    "班"        TEXT NOT NULL DEFAULT '',
    "ライン"     TEXT NOT NULL DEFAULT ''
);

-- 作業者名簿 (Access マスタ: 班員名簿) 読み取り専用として取り込む
CREATE TABLE IF NOT EXISTS "班員名簿" (
    "管理番号"    TEXT PRIMARY KEY,
    "苗字"       TEXT NOT NULL DEFAULT '',
    "班"        TEXT NOT NULL DEFAULT '',
    "名前"       TEXT NOT NULL DEFAULT '',
    "読み"       TEXT NOT NULL DEFAULT '',
    "担当ライン"  TEXT NOT NULL DEFAULT ''
);

-- アクセス権限 (梱包資材マスタ。他のツールと共用) 読み取り専用として取り込む。
-- このツールが読むのは「権限」がライン名の行だけ(calendar_app/access_control.py)
CREATE TABLE IF NOT EXISTS "アクセス権限" (
    "管理番号"    INTEGER PRIMARY KEY,
    "ログインID"  TEXT NOT NULL DEFAULT '',
    "PC名"       TEXT NOT NULL DEFAULT '',
    "権限"       TEXT NOT NULL,
    "有効"       INTEGER NOT NULL DEFAULT 1,
    "備考"       TEXT NOT NULL DEFAULT ''
);

-- dbkit.outbox_sync に見せる「送信用の写し」。
-- outbox_sync は SELECT * した列をそのまま Access へ INSERT するため、
-- SQLite だけが持つ "access_id" 列 (Access には存在しない) を
-- 含めてしまうと INSERT が「そんな列は無い」で失敗する。
-- そのため access_id を除いたビューを経由させる
-- (outbox_sync は読み取りしかしないためビューで問題ない)。
CREATE VIEW IF NOT EXISTS "休み管理_送信用" AS
SELECT "ID","日付","区分","登録内容","識別コード","直","残業者","早出者","班","ライン","記入班","登録日時"
FROM "休み管理";

CREATE VIEW IF NOT EXISTS "削除履歴_送信用" AS
SELECT "ID","削除日時","削除実行者","対象日付","区分","登録内容","識別コード","班","ライン"
FROM "削除履歴";

-- Access への削除転送待ち (INSERT は dbkit.outbox_sync が扱うため、
-- ここには「削除」だけを記録する。詳しくはモジュール docstring 参照)
CREATE TABLE IF NOT EXISTS "_pending_deletes" (
    "seq"          INTEGER PRIMARY KEY AUTOINCREMENT,
    "table_name"   TEXT NOT NULL,
    "access_id"    INTEGER,
    "natural_key"  TEXT NOT NULL DEFAULT '{}',
    "created_at"   TEXT NOT NULL,
    "sent_at"      TEXT
);
CREATE INDEX IF NOT EXISTS "idx_pending_deletes_unsent"
    ON "_pending_deletes" ("sent_at");

-- 取り込み元やバージョンなどのメタ情報
CREATE TABLE IF NOT EXISTS "_sync_meta" (
    "key"   TEXT PRIMARY KEY,
    "value" TEXT NOT NULL DEFAULT ''
);
