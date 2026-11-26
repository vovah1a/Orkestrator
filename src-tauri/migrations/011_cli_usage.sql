ALTER TABLE attempt_reservations ADD COLUMN reported_usage TEXT CHECK(json_valid(reported_usage));
INSERT INTO schema_migrations VALUES(10);
