CREATE TABLE IF NOT EXISTS daily_header (
    report_date TEXT NOT NULL,
    line TEXT NOT NULL,
    shift TEXT NOT NULL,
    page INTEGER NOT NULL,
    worker TEXT,
    day_shift TEXT,
    count TEXT,
    weight_kg TEXT,
    lot_count TEXT,
    coefficient_lot_count TEXT,
    reason TEXT,
    saved_at TEXT NOT NULL,
    dirty INTEGER NOT NULL DEFAULT 1,
    synced_at TEXT,
    content_hash TEXT,
    synced_hash TEXT,
    saved_pc TEXT,
    base_hash TEXT,
    test_mark INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (report_date, line, shift, page)
);
CREATE TABLE IF NOT EXISTS daily_detail (
    report_date TEXT NOT NULL,
    line TEXT NOT NULL,
    shift TEXT NOT NULL,
    page INTEGER NOT NULL,
    row_no INTEGER NOT NULL,
    lot TEXT, zai TEXT, siz TEXT, ken TEXT, kz TEXT, kh TEXT, sz TEXT, sh TEXT,
    hit TEXT, ai TEXT, mai TEXT, tut TEXT, vc TEXT, et TEXT, s TEXT, th TEXT,
    ss TEXT, ths TEXT, sth TEXT, tht TEXT, s4 TEXT, th4 TEXT, s5 TEXT, th5 TEXT,
    con TEXT, wei TEXT, tim TEXT, uni TEXT,
    others1 TEXT, others2 TEXT, others3 TEXT, others4 TEXT, others5 TEXT, others6 TEXT,
    keisu TEXT,
    reason TEXT,
    hiki_no TEXT,
    box_course TEXT,
    break_range TEXT,
    PRIMARY KEY (report_date, line, shift, page, row_no),
    FOREIGN KEY (report_date, line, shift, page)
        REFERENCES daily_header (report_date, line, shift, page)
        ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS packing_report (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    work_date TEXT NOT NULL,
    line_name TEXT NOT NULL,
    shift TEXT NOT NULL,
    worker_name TEXT,
    daytime_operation TEXT,
    reason TEXT,
    pages INTEGER NOT NULL DEFAULT 0,
    operation_time REAL,
    work_time REAL,
    operating_time REAL,
    operating_rate REAL,
    equipment_stop_total REAL,
    setup_stop_total REAL,
    handling_stop_total REAL,
    other_stop_total REAL,
    total_lot_count INTEGER,
    coefficient_lot_count REAL,
    total_quantity REAL,
    total_weight REAL,
    productivity REAL,
    dirty INTEGER NOT NULL DEFAULT 1,
    synced_at TEXT,
    content_hash TEXT,
    synced_hash TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (work_date, line_name, shift)
);
CREATE TABLE IF NOT EXISTS packing_report_detail (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    report_id INTEGER NOT NULL,
    page INTEGER NOT NULL DEFAULT 1,
    row_no INTEGER NOT NULL DEFAULT 0,
    lot_no TEXT,
    material_condition TEXT,
    dimension TEXT,
    incoming_quantity REAL,
    start_hour INTEGER,
    start_minute INTEGER,
    end_hour INTEGER,
    end_minute INTEGER,
    worker_count REAL,
    interleaf TEXT,
    packing_quantity REAL,
    packing_package_count REAL,
    vc_type TEXT,
    actual_quantity REAL,
    actual_weight REAL,
    work_time REAL,
    unit_weight REAL,
    coefficient_lot_count REAL,
    purpose_code TEXT,
    purpose_name TEXT,
    delivery_destination TEXT,
    packing_spec_no TEXT,
    etc TEXT,
    coil_vertical_split TEXT,
    coil_horizontal_split TEXT,
    hiki_no TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (report_id) REFERENCES packing_report (id) ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS packing_stop_detail (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    detail_id INTEGER NOT NULL,
    stop_no INTEGER NOT NULL,
    stop_code TEXT,
    stop_reason TEXT,
    stop_kind TEXT,
    stop_minutes REAL,
    break_range TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (detail_id) REFERENCES packing_report_detail (id)
        ON DELETE CASCADE
);
CREATE TABLE IF NOT EXISTS shift_config (
    shift_key TEXT PRIMARY KEY,
    start_time TEXT NOT NULL,
    end_time TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    target_lines TEXT,
    early_min INTEGER,
    overtime_min INTEGER
);
CREATE TABLE IF NOT EXISTS print_status (
    shift_name TEXT NOT NULL,
    print_date TEXT NOT NULL,
    line TEXT NOT NULL,
    printed_at TEXT NOT NULL,
    PRIMARY KEY (shift_name, print_date, line)
);
CREATE TABLE IF NOT EXISTS shift_handover (
    report_date TEXT NOT NULL,
    line TEXT NOT NULL,
    shift TEXT NOT NULL,
    taken_by TEXT NOT NULL,
    taken_at TEXT NOT NULL,
    findings TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (report_date, line, shift)
);
CREATE TABLE IF NOT EXISTS month_rollover (
    year INTEGER NOT NULL,
    month INTEGER NOT NULL,
    done_at TEXT NOT NULL,
    fingerprint TEXT NOT NULL,
    PRIMARY KEY (year, month)
);
CREATE TABLE IF NOT EXISTS push_history (
    id TEXT PRIMARY KEY,
    pressed_at TEXT NOT NULL,
    report_date TEXT NOT NULL,
    line TEXT NOT NULL,
    shift TEXT NOT NULL,
    pages INTEGER NOT NULL DEFAULT 0,
    worker TEXT NOT NULL DEFAULT '',
    result TEXT NOT NULL,
    failed_pages INTEGER NOT NULL DEFAULT 0,
    detail TEXT NOT NULL DEFAULT '',
    pressed_key TEXT NOT NULL DEFAULT '',
    pressed_by TEXT NOT NULL DEFAULT '',
    via TEXT NOT NULL DEFAULT '',
    terminal TEXT NOT NULL DEFAULT '',
    shared INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE IF NOT EXISTS backfill (
    report_date TEXT NOT NULL,
    line TEXT NOT NULL,
    shift TEXT NOT NULL,
    page INTEGER NOT NULL,
    opened_at TEXT NOT NULL,
    terminal TEXT NOT NULL DEFAULT '',
    note TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (report_date, line, shift, page)
);
CREATE TABLE IF NOT EXISTS page_removal (
    id TEXT PRIMARY KEY,
    report_date TEXT NOT NULL,
    line TEXT NOT NULL,
    shift TEXT NOT NULL,
    page INTEGER NOT NULL,
    removed_at TEXT NOT NULL,
    terminal TEXT NOT NULL DEFAULT '',
    login TEXT NOT NULL DEFAULT '',
    reason TEXT NOT NULL DEFAULT '',
    rows INTEGER NOT NULL DEFAULT 0,
    content_hash TEXT NOT NULL DEFAULT '',
    test_mark INTEGER NOT NULL DEFAULT 0,
    was_sent INTEGER NOT NULL DEFAULT 0,
    kept_file TEXT NOT NULL DEFAULT '',
    shared TEXT NOT NULL DEFAULT '',
    shared_at TEXT NOT NULL DEFAULT '',
    shared_detail TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_page_removal_key
    ON page_removal (report_date, line, shift, page);
CREATE TABLE IF NOT EXISTS sync_log (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    direction TEXT NOT NULL,
    table_name TEXT,
    status TEXT NOT NULL,
    detail TEXT,
    created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_daily_header_dirty ON daily_header (dirty);
CREATE TABLE IF NOT EXISTS backup_pending (
    report_date TEXT NOT NULL,
    line TEXT NOT NULL,
    shift TEXT NOT NULL,
    page INTEGER NOT NULL,
    queued_at TEXT NOT NULL,
    PRIMARY KEY (report_date, line, shift, page)
);
CREATE TABLE IF NOT EXISTS standard_time_pending (
    work_date TEXT NOT NULL,
    line TEXT NOT NULL,
    shift TEXT NOT NULL,
    queued_at TEXT NOT NULL,
    PRIMARY KEY (work_date, line, shift)
);
CREATE INDEX IF NOT EXISTS idx_push_history_shared ON push_history (shared);
CREATE INDEX IF NOT EXISTS idx_push_history_line_date ON push_history (line, report_date);
CREATE INDEX IF NOT EXISTS idx_daily_header_line_date ON daily_header (line, report_date);
CREATE INDEX IF NOT EXISTS idx_packing_report_line_date
    ON packing_report (line_name, work_date);
CREATE INDEX IF NOT EXISTS idx_packing_report_dirty ON packing_report (dirty);
CREATE INDEX IF NOT EXISTS idx_packing_detail_report
    ON packing_report_detail (report_id);
CREATE INDEX IF NOT EXISTS idx_packing_detail_lot
    ON packing_report_detail (lot_no);
CREATE INDEX IF NOT EXISTS idx_packing_stop_detail
    ON packing_stop_detail (detail_id);
