CREATE TABLE pending_activation(singleton INTEGER PRIMARY KEY CHECK(singleton=1),previous TEXT NOT NULL,current TEXT NOT NULL) STRICT;
