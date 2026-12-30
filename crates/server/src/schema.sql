PRAGMA journal_mode=WAL;
BEGIN IMMEDIATE;
CREATE TABLE libraries (
    id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, root TEXT NOT NULL UNIQUE
) STRICT;
CREATE TABLE users (
    id TEXT PRIMARY KEY, username TEXT NOT NULL UNIQUE, hash TEXT NOT NULL,
    download INTEGER NOT NULL, active INTEGER NOT NULL DEFAULT 1,
    role TEXT NOT NULL DEFAULT 'user' CHECK(role IN ('user','admin','root','guest'))
) STRICT;
CREATE TABLE grants (
    user TEXT REFERENCES users, library TEXT REFERENCES libraries, PRIMARY KEY(user,library)
) STRICT;
CREATE TABLE logins (
    id TEXT PRIMARY KEY, user TEXT NOT NULL REFERENCES users,
    access TEXT UNIQUE NOT NULL, refresh TEXT UNIQUE NOT NULL,
    access_until INTEGER NOT NULL, expires INTEGER NOT NULL
) STRICT;
CREATE TABLE items (
    id TEXT PRIMARY KEY, library TEXT NOT NULL REFERENCES libraries,
    digest TEXT NOT NULL, active INTEGER NOT NULL, added INTEGER NOT NULL,
    title TEXT NOT NULL, author TEXT NOT NULL, kind TEXT NOT NULL, tracks TEXT NOT NULL
) STRICT;
CREATE UNIQUE INDEX live_recordings ON items(library,digest) WHERE active=1;
CREATE INDEX listing ON items(library,active,title,id);
CREATE TABLE places (
    user TEXT REFERENCES users, item TEXT REFERENCES items, seconds REAL NOT NULL,
    revision INTEGER NOT NULL, started INTEGER NOT NULL, updated INTEGER NOT NULL,
    finished INTEGER NOT NULL DEFAULT 0, finished_at INTEGER, hidden INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY(user,item)
) STRICT;
CREATE TABLE playback (
    ticket TEXT PRIMARY KEY, login TEXT NOT NULL REFERENCES logins ON DELETE CASCADE,
    item TEXT NOT NULL REFERENCES items, base INTEGER NOT NULL, expires INTEGER NOT NULL
) STRICT;
CREATE INDEX session_owner ON playback(login,item);
CREATE TABLE events (
    seq INTEGER PRIMARY KEY, user TEXT NOT NULL REFERENCES users, item TEXT NOT NULL REFERENCES items,
    revision INTEGER NOT NULL, seconds REAL NOT NULL, updated INTEGER NOT NULL,
    UNIQUE(user,item,revision)
) STRICT;
CREATE TABLE snapshots(
    login TEXT REFERENCES logins ON DELETE CASCADE, item TEXT REFERENCES items, revision INTEGER NOT NULL,
    PRIMARY KEY(login,item)
) STRICT;
CREATE TABLE playback_updates(
    ticket TEXT NOT NULL, user TEXT REFERENCES users, item TEXT REFERENCES items,
    seconds REAL NOT NULL, client_time INTEGER NOT NULL, received INTEGER NOT NULL, outcome TEXT NOT NULL,
    PRIMARY KEY(ticket,client_time,seconds,outcome)
) STRICT;
-- Stable across login revocation. A listener might still have a queued
-- local session even if it has never submitted a single observation.
CREATE TABLE download_history(
    user TEXT REFERENCES users, item TEXT REFERENCES items, PRIMARY KEY(user,item)
) STRICT;
CREATE TABLE downloads(
    login TEXT REFERENCES logins ON DELETE CASCADE, item TEXT REFERENCES items, base INTEGER NOT NULL,
    first_request INTEGER NOT NULL, last_client_update INTEGER NOT NULL, last_session TEXT NOT NULL,
    generation TEXT NOT NULL, PRIMARY KEY(login,item)
) STRICT;
-- Survives logout, re-download and restore. An old session cannot switch copies.
CREATE TABLE offline_sessions(
    user TEXT REFERENCES users, item TEXT REFERENCES items, session TEXT NOT NULL,
    generation TEXT NOT NULL, started INTEGER NOT NULL, held INTEGER NOT NULL,
    PRIMARY KEY(user,item,session)
) STRICT;
CREATE TABLE offline_updates(
    user TEXT REFERENCES users, item TEXT REFERENCES items, session TEXT NOT NULL,
    started INTEGER NOT NULL, updated INTEGER NOT NULL, seconds REAL NOT NULL, outcome TEXT NOT NULL,
    PRIMARY KEY(user,item,session,updated)
) STRICT;
PRAGMA user_version=4;
COMMIT;

-- Version 5. The same migration runs inside an immediate transaction on upgrade.
BEGIN IMMEDIATE;
CREATE TABLE library_policy(
 id INTEGER PRIMARY KEY CHECK(id=1),
 enabled INTEGER NOT NULL DEFAULT 0 CHECK(enabled IN (0,1,2)),
 default_private INTEGER NOT NULL DEFAULT 0 CHECK(default_private IN (0,1)),
 quota INTEGER CHECK(quota>=0)
) STRICT;
INSERT INTO library_policy(id) VALUES(1);
CREATE TRIGGER protection_is_permanent BEFORE UPDATE OF enabled ON library_policy
 WHEN OLD.enabled<>0 AND NEW.enabled=0 BEGIN SELECT RAISE(ABORT,'Pause private uploads instead'); END;
CREATE TABLE private_libraries(
 library TEXT PRIMARY KEY REFERENCES libraries, owner TEXT NOT NULL UNIQUE REFERENCES users
) STRICT;
CREATE TRIGGER fixed_owner BEFORE UPDATE ON private_libraries
 BEGIN SELECT RAISE(ABORT,'Private ownership is permanent'); END;
CREATE TRIGGER retain_owner BEFORE DELETE ON private_libraries
 BEGIN SELECT RAISE(ABORT,'Private ownership is permanent'); END;
CREATE TRIGGER private_grant BEFORE INSERT ON grants
 WHEN NEW.library IN (SELECT library FROM private_libraries)
 BEGIN SELECT RAISE(ABORT,'Private libraries cannot be granted'); END;
CREATE TRIGGER private_regrant BEFORE UPDATE OF library ON grants
 WHEN NEW.library IN (SELECT library FROM private_libraries)
 BEGIN SELECT RAISE(ABORT,'Private libraries cannot be granted'); END;
CREATE TRIGGER private_owner BEFORE INSERT ON private_libraries
 WHEN EXISTS(SELECT 1 FROM grants WHERE library=NEW.library)
 BEGIN SELECT RAISE(ABORT,'Granted libraries cannot be claimed'); END;
CREATE VIEW shared_libraries AS
 SELECT id,CASE WHEN trim(name)='Private' COLLATE NOCASE THEN name||' (shared)' ELSE name END name,root
 FROM libraries WHERE id NOT IN (SELECT library FROM private_libraries);
CREATE VIEW library_access(user,library) AS
 SELECT g.user,g.library FROM grants g JOIN users u ON u.id=g.user WHERE u.active
 UNION ALL SELECT p.owner,p.library FROM private_libraries p JOIN users u ON u.id=p.owner WHERE u.active;
-- Generate an opaque ID once per owner. No root under the state directory or
-- external mount is ever walked for this library.
CREATE VIEW unprovisioned AS SELECT id FROM users WHERE id NOT IN (SELECT owner FROM private_libraries);
CREATE TRIGGER provision INSTEAD OF INSERT ON unprovisioned BEGIN
 INSERT INTO libraries(id,name,root)
 VALUES(lower(hex(randomblob(16))),'@pagehound/'||lower(hex(randomblob(16))),'private:'||lower(hex(randomblob(16))));
 INSERT INTO private_libraries(library,owner) SELECT id,NEW.id FROM libraries WHERE rowid=last_insert_rowid();
END;
CREATE TRIGGER provision_account AFTER INSERT ON users WHEN (SELECT enabled FROM library_policy)<>0
 BEGIN INSERT INTO unprovisioned VALUES(NEW.id); END;
CREATE TRIGGER provision_existing AFTER UPDATE OF enabled ON library_policy WHEN OLD.enabled=0 AND NEW.enabled<>0
 BEGIN INSERT INTO unprovisioned SELECT id FROM users; END;
CREATE TABLE private_sessions(login TEXT PRIMARY KEY REFERENCES logins ON DELETE CASCADE) STRICT;
CREATE TABLE library_limits(user TEXT PRIMARY KEY REFERENCES users,quota INTEGER CHECK(quota>=0)) STRICT;
CREATE TABLE managed_editions(
 item TEXT PRIMARY KEY REFERENCES items, contributor TEXT REFERENCES users, bytes INTEGER NOT NULL CHECK(bytes>=0),
 revision INTEGER NOT NULL DEFAULT 1, retired TEXT
) STRICT;
CREATE TRIGGER audience_change AFTER UPDATE OF library,active ON items
 WHEN NEW.library<>OLD.library OR (OLD.active<>0 AND NEW.active=0) BEGIN
 UPDATE managed_editions SET revision=revision+1 WHERE item=NEW.id;
 DELETE FROM playback WHERE item=NEW.id;
 DELETE FROM downloads WHERE item=NEW.id;
 DELETE FROM snapshots WHERE item=NEW.id;
END;
CREATE TRIGGER retired_stays_retired BEFORE UPDATE OF active ON items
 WHEN OLD.active=0 AND NEW.active<>0 AND EXISTS(SELECT 1 FROM managed_editions WHERE item=OLD.id AND retired IS NOT NULL)
 BEGIN SELECT RAISE(ABORT,'Retired editions cannot be restored'); END;
CREATE VIEW library_usage(user,used,quota) AS
 SELECT u.id,coalesce((SELECT sum(m.bytes) FROM items i JOIN managed_editions m ON m.item=i.id
 WHERE i.library=p.library AND i.active IN (1,2)),0),
 CASE WHEN l.user IS NOT NULL THEN l.quota ELSE s.quota END
 FROM users u CROSS JOIN library_policy s LEFT JOIN library_limits l ON l.user=u.id
 LEFT JOIN private_libraries p ON p.owner=u.id;
PRAGMA user_version=5;
COMMIT;

-- Version 6. Upload-only and retired libraries have opaque, non-path roots.
BEGIN IMMEDIATE;
DROP VIEW shared_libraries;
CREATE VIEW shared_libraries AS
 SELECT id,CASE WHEN trim(name)='Private' COLLATE NOCASE THEN name||' (shared)' ELSE name END name,root
 FROM libraries WHERE id NOT IN (SELECT library FROM private_libraries) AND root NOT LIKE 'retired:%';
CREATE VIEW mounted_libraries AS SELECT * FROM shared_libraries WHERE root GLOB '/*';
CREATE TRIGGER retired_grant BEFORE INSERT ON grants
 WHEN EXISTS(SELECT 1 FROM libraries WHERE id=NEW.library AND root LIKE 'retired:%')
 BEGIN SELECT RAISE(ABORT,'Retired libraries cannot be granted'); END;
CREATE TRIGGER retired_regrant BEFORE UPDATE OF library ON grants
 WHEN EXISTS(SELECT 1 FROM libraries WHERE id=NEW.library AND root LIKE 'retired:%')
 BEGIN SELECT RAISE(ABORT,'Retired libraries cannot be granted'); END;
CREATE TRIGGER retire_empty BEFORE UPDATE OF root ON libraries
 WHEN NEW.root LIKE 'retired:%' AND (EXISTS(SELECT 1 FROM grants WHERE library=NEW.id)
 OR EXISTS(SELECT 1 FROM items WHERE library=NEW.id AND active<>0))
 BEGIN SELECT RAISE(ABORT,'Retire the contents and revoke access first'); END;
CREATE TRIGGER retired_insert BEFORE INSERT ON items
 WHEN NEW.active<>0 AND EXISTS(SELECT 1 FROM libraries WHERE id=NEW.library AND root LIKE 'retired:%')
 BEGIN SELECT RAISE(ABORT,'Retired libraries cannot receive books'); END;
CREATE TRIGGER retired_update BEFORE UPDATE OF library,active ON items
 WHEN NEW.active<>0 AND EXISTS(SELECT 1 FROM libraries WHERE id=NEW.library AND root LIKE 'retired:%')
 BEGIN SELECT RAISE(ABORT,'Retired libraries cannot receive books'); END;
-- A move transfers only the existing tracks. Never walk the former mount.
CREATE TABLE retired_roots(
 library TEXT PRIMARY KEY REFERENCES libraries, root TEXT NOT NULL CHECK(root GLOB '/*')
) STRICT;
CREATE TABLE pinned_media(
 item TEXT PRIMARY KEY REFERENCES items, root TEXT NOT NULL CHECK(root GLOB '/*'), cover BLOB
) STRICT;
CREATE TRIGGER unpin_restored AFTER UPDATE OF digest ON items
 WHEN NEW.digest LIKE 'copy:%' AND OLD.digest NOT LIKE 'copy:%'
 BEGIN DELETE FROM pinned_media WHERE item=NEW.id; END;
-- Pending filesystem changes belong only to this running installation.
CREATE TABLE original_deletions(
 id TEXT PRIMARY KEY, item TEXT NOT NULL REFERENCES items, root TEXT NOT NULL,
 track TEXT NOT NULL CHECK(json_valid(track)), parent TEXT NOT NULL, batch TEXT NOT NULL
) STRICT;
CREATE TABLE edition_trash(name TEXT PRIMARY KEY) STRICT;
PRAGMA user_version=6;
COMMIT;
