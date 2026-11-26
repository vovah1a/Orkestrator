ALTER TABLE attempt_reservations ADD COLUMN profile_index INTEGER NOT NULL DEFAULT 0 CHECK(profile_index >= 0);
ALTER TABLE attempt_reservations ADD COLUMN previous_attempt TEXT REFERENCES attempts(id);
ALTER TABLE attempt_reservations ADD COLUMN expected_tree TEXT CHECK(length(expected_tree)=64);
INSERT INTO schema_migrations VALUES(11);
