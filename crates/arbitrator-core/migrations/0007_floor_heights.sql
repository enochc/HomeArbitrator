-- How high each floor is, in metres up to the next floor. A person measures
-- it (the phone's barometer) or types it in; no source sets it. Room presence
-- uses it to count flights of stairs. NULL: not known, presence assumes 2.8.
ALTER TABLE floors ADD COLUMN height_m REAL;
