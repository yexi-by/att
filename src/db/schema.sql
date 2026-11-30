PRAGMA user_version = 2;
PRAGMA foreign_keys = ON;
PRAGMA journal_mode = WAL;
PRAGMA synchronous = NORMAL;
PRAGMA busy_timeout = 5000;

-- 1. 项目元数据表（单项目核心配置与版本锚点）
CREATE TABLE IF NOT EXISTS projects (
    project_id           INTEGER PRIMARY KEY,
    schema_version       INTEGER NOT NULL CHECK (schema_version = 2),
    name                 TEXT NOT NULL CHECK (length(trim(name)) > 0),
    adapter              TEXT NOT NULL CHECK (adapter IN ('rpg_maker', 'jsonl')),
    engine_flavor        TEXT CHECK (engine_flavor IS NULL OR engine_flavor IN ('mv', 'mz')),
    source_lang          TEXT NOT NULL CHECK (length(trim(source_lang)) > 0),
    target_lang          TEXT NOT NULL CHECK (length(trim(target_lang)) > 0),
    source_root          TEXT NOT NULL CHECK (length(trim(source_root)) > 0),
    adapter_config_json  TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(adapter_config_json)),
    created_at           TEXT NOT NULL,
    updated_at           TEXT NOT NULL,
    last_write_back_at   TEXT,
    CHECK (source_lang != target_lang),
    CHECK (
        (adapter = 'rpg_maker' AND engine_flavor IS NOT NULL AND engine_flavor IN ('mv', 'mz'))
        OR (adapter = 'jsonl' AND engine_flavor IS NULL)
    )
);

-- 2. 语境边界表（Scope）
CREATE TABLE IF NOT EXISTS scopes (
    scope_id       INTEGER PRIMARY KEY,
    project_id     INTEGER NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    scope_key      TEXT NOT NULL CHECK (length(trim(scope_key)) > 0),
    scope_ordinal  INTEGER NOT NULL CHECK (scope_ordinal >= 0),
    title          TEXT NOT NULL DEFAULT '',
    source_file    TEXT NOT NULL CHECK (length(trim(source_file)) > 0),
    metadata_json  TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(metadata_json)),
    UNIQUE (project_id, scope_key),
    UNIQUE (project_id, scope_ordinal)
);

-- 3. 逻辑分组表（Group）
CREATE TABLE IF NOT EXISTS groups (
    group_id       INTEGER PRIMARY KEY,
    scope_id       INTEGER NOT NULL REFERENCES scopes(scope_id) ON DELETE CASCADE,
    group_key      TEXT NOT NULL CHECK (length(trim(group_key)) > 0),
    group_ordinal  INTEGER NOT NULL CHECK (group_ordinal >= 0),
    kind           TEXT NOT NULL CHECK (kind IN (
        'dialogue', 'narration', 'choice', 'scrolling',
        'ui', 'database', 'system', 'plugin', 'script', 'other'
    )),
    context_note   TEXT NOT NULL DEFAULT '',
    metadata_json  TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(metadata_json)),
    UNIQUE (scope_id, group_key),
    UNIQUE (scope_id, group_ordinal)
);

-- 4. 最小翻译单元表（Unit）
CREATE TABLE IF NOT EXISTS units (
    unit_id               INTEGER PRIMARY KEY,
    group_id              INTEGER NOT NULL REFERENCES groups(group_id) ON DELETE CASCADE,
    unit_key              TEXT NOT NULL CHECK (length(trim(unit_key)) > 0),
    unit_ordinal          INTEGER NOT NULL CHECK (unit_ordinal >= 0),
    role                  TEXT NOT NULL CHECK (role IN (
        'speaker', 'body', 'choice', 'prompt', 'title',
        'name', 'nickname', 'profile', 'description',
        'message', 'term', 'label', 'text'
    )),
    source_text           TEXT NOT NULL,
    source_hash           TEXT NOT NULL CHECK (length(source_hash) = 64 AND source_hash NOT GLOB '*[^0-9a-f]*'),
    locator_json          TEXT NOT NULL CHECK (json_valid(locator_json) AND json_type(locator_json) = 'object'),
    protected_spans_json  TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(protected_spans_json)),
    translated_text       TEXT,
    status                TEXT NOT NULL DEFAULT 'pending' CHECK (status IN (
        'pending', 'translated', 'patched', 'rejected', 'skipped'
    )),
    review_flags_json     TEXT NOT NULL DEFAULT '[]' CHECK (json_valid(review_flags_json)),
    error_json            TEXT CHECK (error_json IS NULL OR json_valid(error_json)),
    retry_count           INTEGER NOT NULL DEFAULT 0 CHECK (retry_count >= 0),
    updated_at            TEXT NOT NULL,
    UNIQUE (group_id, unit_key),
    UNIQUE (group_id, unit_ordinal),
    CHECK (
        (status IN ('translated', 'patched') AND translated_text IS NOT NULL)
        OR (status IN ('pending', 'rejected', 'skipped'))
    )
);

-- 5. 外部规则、术语、角色卡与扫描报告快照表
CREATE TABLE IF NOT EXISTS resources (
    resource_id    INTEGER PRIMARY KEY,
    project_id     INTEGER NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    resource_kind  TEXT NOT NULL CHECK (resource_kind IN (
        'terms', 'character_cards', 'extract_rules',
        'placeholder_rules', 'layout_rules', 'scan_report'
    )),
    content_json   TEXT NOT NULL CHECK (json_valid(content_json)),
    content_hash   TEXT NOT NULL CHECK (length(content_hash) = 64 AND content_hash NOT GLOB '*[^0-9a-f]*'),
    updated_at     TEXT NOT NULL,
    UNIQUE (project_id, resource_kind)
);

-- 6. 运行审计与统计日志表（仅写入状态变更型命令；只读 query/status 不落表）
CREATE TABLE IF NOT EXISTS translation_runs (
    run_id         INTEGER PRIMARY KEY,
    project_id     INTEGER NOT NULL REFERENCES projects(project_id) ON DELETE CASCADE,
    command        TEXT NOT NULL CHECK (command IN (
        'init', 'scan', 'extract', 'translate', 'patch', 'write-back'
    )),
    profile_id     TEXT,
    model_id       TEXT,
    status         TEXT NOT NULL CHECK (status IN (
        'running', 'completed', 'partial', 'cancelled', 'failed'
    )),
    stats_json     TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(stats_json)),
    error_summary  TEXT,
    started_at     TEXT NOT NULL,
    finished_at    TEXT
);

-- 索引定义
CREATE INDEX IF NOT EXISTS idx_scopes_project_ord
    ON scopes (project_id, scope_ordinal);

CREATE INDEX IF NOT EXISTS idx_groups_scope_ord
    ON groups (scope_id, group_ordinal);

CREATE INDEX IF NOT EXISTS idx_groups_kind
    ON groups (kind);

CREATE INDEX IF NOT EXISTS idx_units_group_ord
    ON units (group_id, unit_ordinal);

CREATE INDEX IF NOT EXISTS idx_units_status
    ON units (status);

CREATE INDEX IF NOT EXISTS idx_units_source_hash
    ON units (source_hash);

CREATE INDEX IF NOT EXISTS idx_runs_project_started
    ON translation_runs (project_id, started_at DESC);
