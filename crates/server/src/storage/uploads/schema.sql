-- No path, filename, edition, reader or audience on the shared byte record.
CREATE TABLE IF NOT EXISTS managed_objects(
 sha256 TEXT PRIMARY KEY CHECK(length(sha256)=64 AND sha256 NOT GLOB '*[^0-9a-f]*'),
 bytes INTEGER NOT NULL CHECK(bytes>0), stamp TEXT NOT NULL, UNIQUE(sha256,bytes)
) STRICT;
CREATE TABLE IF NOT EXISTS managed_manifests(
 item TEXT PRIMARY KEY REFERENCES uploaded_books(item) ON DELETE CASCADE,
 version INTEGER NOT NULL CHECK(version=1),
 sha256 TEXT NOT NULL CHECK(length(sha256)=64 AND sha256 NOT GLOB '*[^0-9a-f]*')
) STRICT;
CREATE TABLE IF NOT EXISTS managed_tracks(
 item TEXT REFERENCES managed_manifests ON DELETE CASCADE,
 seq INTEGER CHECK(seq>=0), sha256 TEXT NOT NULL, bytes INTEGER NOT NULL,
 PRIMARY KEY(item,seq), FOREIGN KEY(sha256,bytes) REFERENCES managed_objects(sha256,bytes)
) STRICT;
CREATE INDEX IF NOT EXISTS managed_references ON managed_tracks(sha256);
-- Files retained through the recovery window are not live references. They
-- stay linked until the sweep, including after a restart or volume move.
CREATE TABLE IF NOT EXISTS managed_trash(
 leaf TEXT PRIMARY KEY, item TEXT NOT NULL, files TEXT NOT NULL CHECK(json_valid(files)),
 after_ms INTEGER NOT NULL, legacy INTEGER NOT NULL CHECK(legacy IN (0,1))
) STRICT;
CREATE TABLE IF NOT EXISTS managed_recovery(
 sha256 TEXT REFERENCES managed_objects, leaf TEXT REFERENCES managed_trash ON DELETE CASCADE,
 PRIMARY KEY(sha256,leaf)
) STRICT;
CREATE TABLE IF NOT EXISTS managed_sweep(id INTEGER PRIMARY KEY CHECK(id=1), last_ms INTEGER NOT NULL) STRICT;
-- A failed verification is isolated to its edition. Only an edition that
-- was live before the failure can become live automatically after repair.
CREATE TABLE IF NOT EXISTS managed_pending(item TEXT PRIMARY KEY REFERENCES items) STRICT;
CREATE TABLE IF NOT EXISTS managed_resume(
 item TEXT PRIMARY KEY REFERENCES managed_pending ON DELETE CASCADE
) STRICT;
