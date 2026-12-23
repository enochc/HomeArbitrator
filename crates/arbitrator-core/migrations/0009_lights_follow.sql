-- A person's choice for the ready-made "Lights follow people" rule: 1 this
-- device is one of its room's lights, 0 it isn't. NULL: no choice, so the
-- device's kind and name decide. No source sets it.
ALTER TABLE devices ADD COLUMN lights_follow INTEGER;
