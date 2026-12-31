
CREATE TABLE IF NOT EXISTS "端末設定" (
    "端末キー"        TEXT PRIMARY KEY,
    "PC名"            TEXT NOT NULL DEFAULT '',
    "ログインID"       TEXT NOT NULL DEFAULT '',
    "ライン"           TEXT NOT NULL DEFAULT '',
    "次のライン"        TEXT NOT NULL DEFAULT '',
    "保存用DBフォルダ"  TEXT NOT NULL DEFAULT '',
    "マスタDBフォルダ"  TEXT NOT NULL DEFAULT '',
    "版"              TEXT NOT NULL DEFAULT '',
    "最終更新"         TEXT NOT NULL DEFAULT '',
    "未送信のまま終了"   TEXT NOT NULL DEFAULT '',
    "予約日時"         TEXT NOT NULL DEFAULT '',
    "予約者"           TEXT NOT NULL DEFAULT ''
)