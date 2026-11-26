ALTER TABLE attempt_reservations ADD COLUMN sandbox TEXT CHECK(json_valid(sandbox));
INSERT INTO schema_migrations VALUES(8);
