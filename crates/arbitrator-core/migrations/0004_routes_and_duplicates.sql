-- Where an entity comes from inside its source, e.g. ["control4", "Philips"]:
-- the integration, then the maker if it differs. Shown as a route.
ALTER TABLE entities ADD COLUMN via TEXT NOT NULL DEFAULT '[]';

-- After a merge a device can reach the same thing by more than one route.
-- This entity (entities.id) is tried first; NULL means the first by id.
ALTER TABLE devices ADD COLUMN preferred_entity INTEGER;

-- Device pairs someone said are not the same thing (a < b), so they are not
-- suggested again.
CREATE TABLE not_duplicates (
    a INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    b INTEGER NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    PRIMARY KEY (a, b)
);
