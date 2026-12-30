-- Decisions store selectors and a digest, never a second copy of catalog
-- metadata. Losing the login drops its outstanding confirmations.
CREATE TABLE IF NOT EXISTS sharing_decisions(
 id TEXT PRIMARY KEY, generation INTEGER NOT NULL, user TEXT NOT NULL REFERENCES users,
 login TEXT NOT NULL REFERENCES logins ON DELETE CASCADE, request TEXT NOT NULL,
 snapshot TEXT NOT NULL, expires INTEGER NOT NULL,
 UNIQUE(generation,login,request,snapshot)
) STRICT;
CREATE INDEX IF NOT EXISTS sharing_expiry ON sharing_decisions(expires);
CREATE TABLE IF NOT EXISTS sharing_receipts(
 generation INTEGER, user TEXT REFERENCES users, operation TEXT,
 fingerprint TEXT NOT NULL, response TEXT NOT NULL,
 PRIMARY KEY(generation,user,operation)
) STRICT;
-- Never joined by the catalog. Reapply only when this same contributor
-- returns this same edition to their own private library.
CREATE TABLE IF NOT EXISTS private_edition_edits(
 item TEXT PRIMARY KEY REFERENCES items ON DELETE CASCADE, owner TEXT NOT NULL REFERENCES users,
 data TEXT NOT NULL, original TEXT NOT NULL, source TEXT NOT NULL, cover BLOB, original_cover BLOB
) STRICT;

-- The upload transaction installs file evidence before publishing its root.
-- Capture that immutable input once, before any personal edits. Upgrades
-- never try to infer it from a reader's existing metadata or cover history.
CREATE TABLE IF NOT EXISTS sharing_file_details(
 item TEXT PRIMARY KEY REFERENCES uploaded_books ON DELETE CASCADE,
 data TEXT NOT NULL CHECK(json_valid(data))
) STRICT;
CREATE TRIGGER IF NOT EXISTS remember_file_details AFTER INSERT ON uploaded_books BEGIN
 INSERT OR IGNORE INTO sharing_file_details
 SELECT NEW.item,data FROM metadata WHERE item=NEW.item AND source='File'
 AND revision=1 AND data=original;
END;
