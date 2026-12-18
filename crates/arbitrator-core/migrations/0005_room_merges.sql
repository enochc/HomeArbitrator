-- Rooms folded into another room. The old room's source area (when it had
-- one) keeps landing in the room it went into, even if the source still has
-- the area, and its names stay spoken aliases of that room.
CREATE TABLE room_merges (
    id          INTEGER PRIMARY KEY,
    room_id     INTEGER NOT NULL REFERENCES rooms(id) ON DELETE CASCADE,
    source_id   TEXT REFERENCES sources(id) ON DELETE CASCADE,
    external_id TEXT,
    names       TEXT NOT NULL DEFAULT '[]', -- JSON array: the old name and aliases
    merged_at   INTEGER NOT NULL,
    UNIQUE (source_id, external_id)
);
CREATE INDEX room_merges_room ON room_merges(room_id);
