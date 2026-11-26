CREATE TABLE scheduler_queue(task_id TEXT PRIMARY KEY REFERENCES tasks(id),requested_ms INTEGER NOT NULL,reason TEXT NOT NULL) STRICT;
CREATE INDEX queue_order ON scheduler_queue(requested_ms,task_id);
INSERT INTO schema_migrations VALUES(3);
