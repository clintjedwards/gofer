CREATE TABLE IF NOT EXISTS events (
    id       TEXT    NOT NULL,
    kind     TEXT    NOT NULL,
    details  TEXT    NOT NULL,
    emitted  TEXT    NOT NULL,
    PRIMARY KEY (id)
) STRICT;
