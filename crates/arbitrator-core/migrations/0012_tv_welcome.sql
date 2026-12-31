-- "Lights follow people" in this room: while its TV is on, the lights stay off
-- and whoever comes in is welcomed on the screen. Off until someone wants it.
ALTER TABLE rooms ADD COLUMN tv_welcome INTEGER NOT NULL DEFAULT 0;
