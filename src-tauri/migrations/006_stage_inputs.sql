CREATE TABLE repository_findings(
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    version_id TEXT NOT NULL REFERENCES artifact_versions(id),
    findings TEXT NOT NULL CHECK(json_valid(findings))
) STRICT;
CREATE TABLE test_diagnostics(
    task_id TEXT PRIMARY KEY REFERENCES tasks(id),
    failed_version TEXT NOT NULL REFERENCES artifact_versions(id)
) STRICT;
INSERT INTO schema_migrations VALUES(5);
