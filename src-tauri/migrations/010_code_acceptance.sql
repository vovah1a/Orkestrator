ALTER TABLE specification_state ADD COLUMN harness_version TEXT REFERENCES artifact_versions(id);
CREATE TABLE code_acceptance(
    work_item_id TEXT PRIMARY KEY REFERENCES work_items(id),
    spec_id TEXT NOT NULL REFERENCES artifact_versions(id),
    code_id TEXT NOT NULL REFERENCES artifact_versions(id),
    tree_digest TEXT NOT NULL CHECK(length(tree_digest)=64),
    review_id TEXT REFERENCES artifact_versions(id),
    test_id TEXT REFERENCES artifact_versions(id),
    check_results TEXT CHECK(json_valid(check_results))
) STRICT;
INSERT INTO schema_migrations VALUES(9);
