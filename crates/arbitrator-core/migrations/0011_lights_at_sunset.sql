-- Whether the ready-made "Lights follow people" rule also turns this room's
-- lights on at sunset when someone is already there. No source sets it.
ALTER TABLE rooms ADD COLUMN lights_at_sunset INTEGER NOT NULL DEFAULT 1;
