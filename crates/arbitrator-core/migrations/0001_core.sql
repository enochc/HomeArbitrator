-- M1: sources, rooms, devices, entities, state, events, clients.
-- Facts, rules, presence and the command log arrive with later milestones.
-- Times are Unix seconds unless the column says otherwise.

CREATE TABLE sources (
    id         TEXT PRIMARY KEY,          -- connector instance, e.g. ha_main
    kind       TEXT NOT NULL,             -- connector type, e.g. home_assistant
    config     TEXT NOT NULL DEFAULT '{}',-- non-secret settings only; tokens stay in env
    status     TEXT NOT NULL DEFAULT 'new',
    last_error TEXT,
    last_sync  INTEGER
);

CREATE TABLE rooms (
    id               INTEGER PRIMARY KEY,
    name             TEXT NOT NULL,
    floor            TEXT,
    aliases          TEXT NOT NULL DEFAULT '[]', -- JSON array of spoken names
    source_id        TEXT REFERENCES sources(id) ON DELETE SET NULL,
    external_id      TEXT,                       -- e.g. Home Assistant area_id
    name_set_by_user INTEGER NOT NULL DEFAULT 0, -- 1 stops sync renaming it
    UNIQUE (source_id, external_id)
);

-- A device is Arbitrator's view of one physical thing: its own name, room and
-- aliases. Sources only reach it through entities.
CREATE TABLE devices (
    id               INTEGER PRIMARY KEY,
    name             TEXT NOT NULL,
    aliases          TEXT NOT NULL DEFAULT '[]',
    room_id          INTEGER REFERENCES rooms(id) ON DELETE SET NULL,
    kind             TEXT NOT NULL,
    hidden           INTEGER NOT NULL DEFAULT 0,
    name_set_by_user INTEGER NOT NULL DEFAULT 0,
    room_set_by_user INTEGER NOT NULL DEFAULT 0,
    created_at       INTEGER NOT NULL
);

-- Link from a device to one source's ID for it.
CREATE TABLE entities (
    id              INTEGER PRIMARY KEY,
    device_id       INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    source_id       TEXT NOT NULL REFERENCES sources(id) ON DELETE CASCADE,
    external_id     TEXT NOT NULL,             -- e.g. light.office_lamp
    external_device TEXT,                      -- source's device grouping, if any
    name            TEXT NOT NULL,
    domain          TEXT NOT NULL,
    actions         TEXT NOT NULL DEFAULT '[]',-- JSON array
    present         INTEGER NOT NULL DEFAULT 1,-- 0 once the source stops reporting it
    UNIQUE (source_id, external_id)
);
CREATE INDEX entities_device ON entities(device_id);
CREATE INDEX entities_external_device ON entities(source_id, external_device);

-- Latest state per entity, written in place.
CREATE TABLE state (
    entity_id  INTEGER PRIMARY KEY REFERENCES entities(id) ON DELETE CASCADE,
    value      TEXT NOT NULL,
    attributes TEXT NOT NULL DEFAULT '{}', -- JSON object, source-filtered
    changed    TEXT,                       -- source's own timestamp text
    updated_at INTEGER NOT NULL
);

-- Append-only log of real changes, trimmed to a retention window.
CREATE TABLE events (
    id        INTEGER PRIMARY KEY,
    at        INTEGER NOT NULL,
    kind      TEXT NOT NULL,              -- state, ...
    entity_id INTEGER REFERENCES entities(id) ON DELETE SET NULL,
    data      TEXT NOT NULL DEFAULT '{}'
);
CREATE INDEX events_at ON events(at);

-- App installs and scanners. Only a hash of each token is kept.
CREATE TABLE clients (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL UNIQUE,
    token_hash TEXT NOT NULL UNIQUE,
    created_at INTEGER NOT NULL,
    last_seen  INTEGER,
    revoked    INTEGER NOT NULL DEFAULT 0
);
