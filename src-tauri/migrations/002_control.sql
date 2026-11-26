CREATE TABLE active_workspace (
    singleton INTEGER PRIMARY KEY CHECK(singleton = 1),
    generation TEXT NOT NULL UNIQUE
) STRICT;
