CREATE TABLE schema_migrations(version INTEGER PRIMARY KEY) STRICT;
INSERT INTO schema_migrations VALUES(1);
CREATE TABLE workspace_settings(key TEXT PRIMARY KEY, revision INTEGER NOT NULL, value TEXT NOT NULL CHECK(json_valid(value))) STRICT;
CREATE TABLE projects(id TEXT PRIMARY KEY, revision INTEGER NOT NULL, config TEXT NOT NULL CHECK(json_valid(config))) STRICT;
CREATE TABLE workflows(id TEXT PRIMARY KEY, revision INTEGER NOT NULL, config TEXT NOT NULL CHECK(json_valid(config))) STRICT;
CREATE TABLE workflow_stages(workflow_id TEXT NOT NULL REFERENCES workflows(id), id TEXT NOT NULL, ordinal INTEGER NOT NULL,
    config TEXT NOT NULL CHECK(json_valid(config)), PRIMARY KEY(workflow_id,id), UNIQUE(workflow_id,ordinal)) STRICT;
CREATE TABLE connections(id TEXT PRIMARY KEY, revision INTEGER NOT NULL, config TEXT NOT NULL CHECK(json_valid(config))) STRICT;
CREATE TABLE modes(id TEXT PRIMARY KEY, revision INTEGER NOT NULL, config TEXT NOT NULL CHECK(json_valid(config))) STRICT;
CREATE TABLE tasks(id TEXT PRIMARY KEY, revision INTEGER NOT NULL, title TEXT NOT NULL,
    project_id TEXT REFERENCES projects(id), workflow_id TEXT REFERENCES workflows(id), mode_id TEXT REFERENCES modes(id),
    config TEXT NOT NULL CHECK(json_valid(config)), status TEXT NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0,1)), created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL) STRICT;
CREATE INDEX tasks_page ON tasks(archived, updated_ms DESC, id);
CREATE TABLE messages(id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id), role TEXT NOT NULL, body TEXT NOT NULL, created_ms INTEGER NOT NULL) STRICT;
CREATE INDEX messages_page ON messages(task_id,created_ms,id);
CREATE TABLE drafts(task_id TEXT PRIMARY KEY REFERENCES tasks(id), revision INTEGER NOT NULL, body TEXT NOT NULL) STRICT;
CREATE TABLE objects(digest TEXT PRIMARY KEY CHECK(length(digest)=64 AND digest NOT GLOB '*[^0-9a-f]*'), size_bytes INTEGER NOT NULL CHECK(size_bytes>=0)) STRICT;
CREATE TABLE object_refs(owner_type TEXT NOT NULL,owner_id TEXT NOT NULL,digest TEXT NOT NULL REFERENCES objects(digest),
    PRIMARY KEY(owner_type,owner_id,digest)) STRICT;
CREATE INDEX refs_by_digest ON object_refs(digest);
CREATE TABLE runs(id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id), created_ms INTEGER NOT NULL, status TEXT NOT NULL) STRICT;
CREATE TABLE work_items(id TEXT PRIMARY KEY,task_id TEXT NOT NULL REFERENCES tasks(id),ordinal INTEGER NOT NULL,criteria TEXT NOT NULL, dependencies TEXT NOT NULL CHECK(json_valid(dependencies))) STRICT;
CREATE TABLE stage_instances(id TEXT PRIMARY KEY, task_id TEXT NOT NULL REFERENCES tasks(id), workflow_id TEXT NOT NULL,stage_id TEXT NOT NULL,
    work_item_id TEXT NOT NULL REFERENCES work_items(id), UNIQUE(task_id,workflow_id,stage_id,work_item_id)) STRICT;
CREATE TABLE attempts(id TEXT PRIMARY KEY, run_id TEXT NOT NULL REFERENCES runs(id), instance_id TEXT NOT NULL REFERENCES stage_instances(id),
    ordinal INTEGER NOT NULL CHECK(ordinal>0), status TEXT NOT NULL, plan TEXT NOT NULL CHECK(json_valid(plan)), input_digest TEXT REFERENCES objects(digest),
    parent_id TEXT REFERENCES attempts(id), pid INTEGER, UNIQUE(instance_id,ordinal)) STRICT;
CREATE TABLE execution_events(sequence INTEGER PRIMARY KEY AUTOINCREMENT, task_id TEXT REFERENCES tasks(id), attempt_id TEXT REFERENCES attempts(id),
    kind TEXT NOT NULL,payload TEXT NOT NULL CHECK(json_valid(payload))) STRICT;
CREATE TABLE artifacts(id TEXT PRIMARY KEY,task_id TEXT NOT NULL REFERENCES tasks(id),kind TEXT NOT NULL) STRICT;
CREATE TABLE artifact_versions(id TEXT PRIMARY KEY, artifact_id TEXT NOT NULL REFERENCES artifacts(id), digest TEXT NOT NULL REFERENCES objects(digest),
    ordinal INTEGER NOT NULL, UNIQUE(artifact_id,ordinal), UNIQUE(id,digest)) STRICT;
CREATE TABLE decisions(id TEXT PRIMARY KEY,version_id TEXT NOT NULL,digest TEXT NOT NULL,decision TEXT NOT NULL,created_ms INTEGER NOT NULL,
    FOREIGN KEY(version_id,digest) REFERENCES artifact_versions(id,digest)) STRICT;
CREATE TABLE usage_records(id TEXT PRIMARY KEY,attempt_id TEXT NOT NULL UNIQUE REFERENCES attempts(id),snapshot TEXT NOT NULL CHECK(json_valid(snapshot)),
    input_tokens TEXT, output_tokens TEXT, cache_tokens TEXT) STRICT;
CREATE TABLE mutation_requests(request_id TEXT PRIMARY KEY, request_digest TEXT NOT NULL, response TEXT NOT NULL CHECK(json_valid(response))) STRICT;
CREATE TABLE snapshot_pins(id TEXT PRIMARY KEY) STRICT;
CREATE TABLE pinned_objects(pin_id TEXT NOT NULL REFERENCES snapshot_pins(id) ON DELETE CASCADE, digest TEXT NOT NULL REFERENCES objects(digest),
    PRIMARY KEY(pin_id,digest)) STRICT;
