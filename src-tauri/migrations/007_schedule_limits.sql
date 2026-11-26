ALTER TABLE schedule ADD COLUMN pending_correction TEXT;
CREATE TABLE workspace_identities(task_id TEXT PRIMARY KEY REFERENCES tasks(id), identities TEXT NOT NULL CHECK(json_valid(identities))) STRICT;
INSERT INTO schema_migrations VALUES(6);
