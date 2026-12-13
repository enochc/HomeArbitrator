-- M2: names people choose, and what moves over from MeatHandler.

-- The source's own name, kept so a person's rename can be undone.
ALTER TABLE rooms ADD COLUMN source_name TEXT;
ALTER TABLE devices ADD COLUMN source_name TEXT;
UPDATE rooms SET source_name = name;
-- Room aliases and floor also come from the source until a person sets them.
ALTER TABLE rooms ADD COLUMN aliases_set_by_user INTEGER NOT NULL DEFAULT 0;
ALTER TABLE rooms ADD COLUMN floor_set_by_user INTEGER NOT NULL DEFAULT 0;
UPDATE devices SET source_name = name;

-- House facts, one line each, in the order people see them.
CREATE TABLE facts (
    id         INTEGER PRIMARY KEY,
    position   INTEGER NOT NULL,
    text       TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

-- Named rule sets. The answer gate is name 'answer_gate', body is its JSON.
CREATE TABLE rules (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL UNIQUE,
    kind       TEXT NOT NULL,
    body       TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);

-- The voice command log (was voice-log.jsonl).
CREATE TABLE commands (
    id        INTEGER PRIMARY KEY,
    at        INTEGER NOT NULL,       -- Unix seconds
    time      TEXT NOT NULL,          -- as written, with its UTC offset
    heard     TEXT NOT NULL,
    room      TEXT,
    ok        INTEGER,
    say       TEXT,
    source    TEXT,
    action    TEXT,
    entity_id TEXT,
    value     REAL,
    ms        INTEGER,
    data      TEXT NOT NULL DEFAULT '{}', -- the full original entry
    UNIQUE (time, heard)
);
CREATE INDEX commands_at ON commands(at);
