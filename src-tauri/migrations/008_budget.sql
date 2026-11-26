CREATE TABLE task_budgets(task_id TEXT PRIMARY KEY REFERENCES tasks(id),ledger TEXT NOT NULL CHECK(json_valid(ledger))) STRICT;
CREATE TABLE attempt_reservations(attempt_id TEXT PRIMARY KEY REFERENCES attempts(id),task_id TEXT NOT NULL REFERENCES tasks(id),
    handle TEXT NOT NULL,source TEXT NOT NULL,policy_digest TEXT NOT NULL,usage TEXT CHECK(json_valid(usage)),UNIQUE(task_id,handle)) STRICT;
CREATE INDEX pending_budget ON attempt_reservations(task_id) WHERE usage IS NULL;
INSERT INTO schema_migrations VALUES(7);
