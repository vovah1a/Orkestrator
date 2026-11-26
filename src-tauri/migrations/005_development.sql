CREATE TABLE specification_state (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    version_id TEXT NOT NULL REFERENCES artifact_versions(id),
    requirements_epoch INTEGER NOT NULL,
    review_id TEXT REFERENCES artifact_versions(id),
    approved_review TEXT REFERENCES artifact_versions(id)
) STRICT;
CREATE TABLE decompositions (
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    plan TEXT NOT NULL CHECK(json_valid(plan))
) STRICT;
INSERT INTO schema_migrations VALUES(4);
