-- M4: House > Floors > Rooms.
--
-- A house groups everything one household owns. Sources belong to a house
-- (one Home Assistant instance is one house), and rooms and floors follow
-- their source's house. Most setups have exactly one, made here.

CREATE TABLE houses (
    id         INTEGER PRIMARY KEY,
    name       TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
INSERT INTO houses (id, name, created_at) VALUES (1, 'Home', CAST(strftime('%s', 'now') AS INTEGER));

ALTER TABLE sources ADD COLUMN house_id INTEGER NOT NULL DEFAULT 1; -- houses(id)

-- Floors from a source (Home Assistant's floor registry) or made by a person
-- (no source). `level` orders them: 0 ground, 1 up, -1 basement.
CREATE TABLE floors (
    id               INTEGER PRIMARY KEY,
    house_id         INTEGER NOT NULL DEFAULT 1 REFERENCES houses(id) ON DELETE CASCADE,
    name             TEXT NOT NULL,
    source_name      TEXT,
    level            INTEGER,
    source_id        TEXT REFERENCES sources(id) ON DELETE SET NULL,
    external_id      TEXT,
    name_set_by_user INTEGER NOT NULL DEFAULT 0,
    level_set_by_user INTEGER NOT NULL DEFAULT 0,
    UNIQUE (source_id, external_id)
);

ALTER TABLE rooms ADD COLUMN house_id INTEGER NOT NULL DEFAULT 1; -- houses(id)
ALTER TABLE rooms ADD COLUMN floor_id INTEGER REFERENCES floors(id) ON DELETE SET NULL;

-- Rooms carried their floor as a name until now. Turn each distinct name into
-- a floor; the next sync links them to Home Assistant's floors by name.
INSERT INTO floors (house_id, name, source_name)
    SELECT DISTINCT 1, floor, floor FROM rooms WHERE floor IS NOT NULL AND trim(floor) <> '';
UPDATE rooms SET floor_id = (SELECT f.id FROM floors f WHERE f.name = rooms.floor AND f.source_id IS NULL)
    WHERE floor IS NOT NULL;
-- rooms.floor stays as a dead column; nothing reads or writes it after this.
