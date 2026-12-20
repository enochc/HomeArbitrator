-- Phones that advertise a room presence beacon, and the name each one goes
-- by. Only the name is kept: which room a phone is in and when it was last
-- heard live in memory and start empty after a restart.
CREATE TABLE phones (
    beacon     TEXT PRIMARY KEY,         -- "major-minor", lower case
    name       TEXT NOT NULL,
    custom     INTEGER NOT NULL DEFAULT 0, -- 1: set by hand, the phone's own name no longer replaces it
    updated_at INTEGER NOT NULL
);
