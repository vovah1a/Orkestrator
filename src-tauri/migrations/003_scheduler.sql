CREATE TABLE schedule(
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    workflow_id TEXT NOT NULL REFERENCES workflows(id),
    stage_id TEXT NOT NULL,
    work_item_id TEXT NOT NULL REFERENCES work_items(id),
    cycles INTEGER NOT NULL DEFAULT 0 CHECK(cycles>=0),
    requirements_epoch INTEGER NOT NULL DEFAULT 0,
    reason TEXT NOT NULL,
    run_id TEXT REFERENCES runs(id)
) STRICT;
CREATE TABLE repository_reservations(
    identity TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id)
) STRICT;
CREATE INDEX reservations_by_task ON repository_reservations(task_id);
CREATE UNIQUE INDEX unique_work_item_ordinal ON work_items(task_id,ordinal);
CREATE INDEX attempts_by_run ON attempts(run_id,status);
CREATE INDEX runs_by_task ON runs(task_id);
ALTER TABLE attempts ADD COLUMN supervisor_identity TEXT;
ALTER TABLE attempts ADD COLUMN requirements_epoch INTEGER NOT NULL DEFAULT 0;
ALTER TABLE decisions ADD COLUMN comment TEXT NOT NULL DEFAULT '';
CREATE TABLE stage_outputs(
    attempt_id TEXT PRIMARY KEY REFERENCES attempts(id),
    version_id TEXT NOT NULL REFERENCES artifact_versions(id),
    requirements_epoch INTEGER NOT NULL,
    criteria_met INTEGER NOT NULL CHECK(criteria_met IN(0,1))
) STRICT;
INSERT INTO schema_migrations VALUES(2);
