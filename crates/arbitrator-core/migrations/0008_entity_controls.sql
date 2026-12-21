-- What each entity's actions accept, as the source reports it: the choices
-- for option-taking actions (fan presets, thermostat modes, media sources)
-- and the ranges for value-taking ones (setpoint limits, fan speed steps).
-- JSON in the shape of arbitrator_api::Controls. Written at discovery, not
-- on every pushed state change, since it rarely changes.
ALTER TABLE entities ADD COLUMN controls TEXT NOT NULL DEFAULT '{}';
