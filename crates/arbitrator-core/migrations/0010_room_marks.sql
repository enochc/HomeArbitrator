-- What the BLE room scanners hear of a phone that is in a room, saved when
-- someone marks the room ("I just walked in"). Room presence compares later
-- readings with these. A mark belongs to a room: it doesn't say whose phone
-- it was or when, so it is no record of where anyone has been.
CREATE TABLE room_marks (
    id   INTEGER PRIMARY KEY AUTOINCREMENT, -- higher is newer
    room TEXT NOT NULL                      -- the room as its scanner calls it
);
CREATE TABLE room_mark_levels (
    mark_id INTEGER NOT NULL REFERENCES room_marks(id) ON DELETE CASCADE,
    scanner TEXT NOT NULL,                  -- the scanner's room name
    rssi    REAL NOT NULL,                  -- average in dBm; a scanner not listed heard nothing
    PRIMARY KEY (mark_id, scanner)
);
